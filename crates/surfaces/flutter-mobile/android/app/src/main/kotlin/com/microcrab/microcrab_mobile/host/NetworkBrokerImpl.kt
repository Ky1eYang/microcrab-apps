package com.microcrab.microcrab_mobile.host

import android.os.IBinder
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.URI
import java.util.concurrent.atomic.AtomicBoolean
import javax.net.ssl.HttpsURLConnection

/**
 * Trusted host-side per-hop HTTP broker.
 *
 * Security invariants:
 * - Uses standard Android platform system CA verification via `HttpsURLConnection`
 *   (no custom `TrustManager`, no self-signed pin overrides, no hostname bypass).
 * - Resolves DNS via `InetAddress.getAllByName` and rejects loopback, RFC1918
 *   private, link-local, carrier-grade NAT (100.64.0.0/10), IPv6 ULA (fc00::/7),
 *   unspecified, and multicast destinations (including IPv4-mapped IPv6).
 * - Disables automatic redirects (`instanceFollowRedirects = false`) so Bashkit
 *   submits every redirect hop back through this policy check.
 * - Strips ambient `Cookie`, `Cookie2`, `Authorization`, and
 *   `Proxy-Authorization` headers unless explicitly enabled.
 * - Enforces response byte caps and per-hop timeouts, and fails closed when
 *   cancelled or revoked.
 */
class NetworkBrokerImpl(
    private val defaultMaxResponseBytes: Int = DEFAULT_MAX_RESPONSE_BYTES,
    private val defaultTimeoutMs: Int = DEFAULT_TIMEOUT_MS,
    private val allowCredentials: Boolean = false,
    private val allowedHosts: Set<String>? = null,
    private val testLoopbackAllowlist: TestLoopbackAllowlist? = null,
) {
    /**
     * Explicit test-only allowlist allowing instrumented device tests to reach
     * an in-process loopback HTTP test responder. Always `null` in production.
     */
    data class TestLoopbackAllowlist(
        val allowedAuthorities: Set<String>,
    ) {
        fun permits(uri: URI): Boolean {
            val host = uri.host?.lowercase() ?: return false
            val port = if (uri.port > 0) uri.port else if (uri.scheme == "https") 443 else 80
            return allowedAuthorities.contains("$host:$port")
        }
    }

    companion object {
        const val DEFAULT_MAX_RESPONSE_BYTES = 2 * 1024 * 1024
        const val DEFAULT_TIMEOUT_MS = 30_000
        private val CREDENTIAL_HEADERS = setOf(
            "cookie",
            "cookie2",
            "authorization",
            "proxy-authorization",
        )
        private val FORBIDDEN_OVERRIDE_HEADERS = setOf(
            "host",
            "content-length",
            "transfer-encoding",
            "connection",
        )

        /**
         * Classify an IP address as non-public (blocked under default egress policy).
         */
        fun isDisallowedAddress(addr: InetAddress): Boolean {
            if (addr.isAnyLocalAddress || addr.isLoopbackAddress || addr.isLinkLocalAddress ||
                addr.isMulticastAddress || addr.isSiteLocalAddress
            ) {
                return true
            }
            val raw = addr.address
            return when (addr) {
                is Inet4Address -> isDisallowedIpv4Bytes(raw)
                is Inet6Address -> {
                    if (raw.size != 16) return true
                    val b0 = raw[0].toInt() and 0xFF
                    // Unique Local Addresses fc00::/7
                    if ((b0 and 0xFE) == 0xFC) return true
                    // IPv4-mapped IPv6 ::ffff:a.b.c.d
                    val isMapped = (0 until 10).all { raw[it].toInt() == 0 } &&
                        (raw[10].toInt() and 0xFF) == 0xFF &&
                        (raw[11].toInt() and 0xFF) == 0xFF
                    if (isMapped) {
                        val v4 = byteArrayOf(raw[12], raw[13], raw[14], raw[15])
                        isDisallowedIpv4Bytes(v4)
                    } else {
                        false
                    }
                }
                else -> true
            }
        }

        private fun isDisallowedIpv4Bytes(b: ByteArray): Boolean {
            if (b.size != 4) return true
            val b0 = b[0].toInt() and 0xFF
            val b1 = b[1].toInt() and 0xFF
            return when {
                b0 == 0 -> true // 0.0.0.0/8
                b0 == 10 -> true // 10.0.0.0/8
                b0 == 100 && b1 in 64..127 -> true // 100.64.0.0/10 CGNAT
                b0 == 127 -> true // 127.0.0.0/8
                b0 == 169 && b1 == 254 -> true // 169.254.0.0/16 link-local
                b0 == 172 && b1 in 16..31 -> true // 172.16.0.0/12
                b0 == 192 && b1 == 168 -> true // 192.168.0.0/16
                b0 == 198 && (b1 == 18 || b1 == 19) -> true // benchmarking
                b0 >= 224 -> true // multicast / reserved
                else -> false
            }
        }
    }

    fun asBinder(revoked: AtomicBoolean, cancelled: AtomicBoolean): IBinder {
        return AndroidHostContracts.BrokerCallBinder(
            AndroidHostContracts.NETWORK_BROKER_DESCRIPTOR,
        ) { requestJson, body ->
            if (revoked.get() || cancelled.get()) {
                return@BrokerCallBinder AndroidHostContracts.errorReply(
                    "unavailable",
                    if (revoked.get()) "network broker revoked" else "execution cancelled",
                )
            }
            executeHop(requestJson, body, revoked, cancelled)
        }
    }

    fun executeHop(
        requestJson: String,
        body: ByteArray,
        revoked: AtomicBoolean,
        cancelled: AtomicBoolean,
    ): ByteArray {
        var conn: HttpURLConnection? = null
        return try {
            val req = JSONObject(requestJson)
            val method = req.optString("method", "GET").uppercase()
            val urlString = req.optString("url", "")
            val maxBytes = req.optInt("max_response_bytes", defaultMaxResponseBytes)
                .coerceAtLeast(1)
                .coerceAtMost(defaultMaxResponseBytes)
            val timeoutMs = req.optLong("timeout_ms", defaultTimeoutMs.toLong())
                .coerceAtLeast(100L)
                .coerceAtMost(defaultTimeoutMs.toLong())
                .toInt()
            val connectTimeoutMs = req.optLong("connect_timeout_ms", timeoutMs.toLong())
                .coerceAtLeast(100L)
                .coerceAtMost(timeoutMs.toLong())
                .toInt()

            if (revoked.get() || cancelled.get()) {
                return AndroidHostContracts.errorReply("permission_denied", "network broker unavailable")
            }

            val uri = try {
                URI(urlString)
            } catch (t: Throwable) {
                return AndroidHostContracts.errorReply("invalid_request", "invalid URL: ${t.message}")
            }
            val scheme = uri.scheme?.lowercase() ?: ""
            if (scheme != "http" && scheme != "https") {
                return AndroidHostContracts.errorReply("permission_denied", "unsupported URL scheme: $scheme")
            }
            val host = uri.host ?: return AndroidHostContracts.errorReply("invalid_request", "missing URL host")
            val testPermitted = testLoopbackAllowlist?.permits(uri) == true

            if (allowedHosts != null && !testPermitted && !allowedHosts.contains(host.lowercase())) {
                return AndroidHostContracts.errorReply("permission_denied", "host not in allowlist: $host")
            }

            // Resolve and validate every returned address before connecting.
            val addresses = try {
                InetAddress.getAllByName(host)
            } catch (t: Throwable) {
                return AndroidHostContracts.errorReply("io", "DNS resolution failed for $host: ${t.message}")
            }
            if (addresses.isEmpty()) {
                return AndroidHostContracts.errorReply("permission_denied", "host resolved to no addresses: $host")
            }
            if (!testPermitted) {
                for (addr in addresses) {
                    if (isDisallowedAddress(addr)) {
                        return AndroidHostContracts.errorReply(
                            "permission_denied",
                            "destination IP denied by egress policy: $host",
                        )
                    }
                }
            }

            if (revoked.get() || cancelled.get()) {
                return AndroidHostContracts.errorReply("permission_denied", "network broker revoked")
            }

            val url = uri.toURL()
            val opened = url.openConnection() as? HttpURLConnection
                ?: return AndroidHostContracts.errorReply("io", "failed to open HTTP connection")
            conn = opened
            if (opened is HttpsURLConnection) {
                // Intentionally keep Android's default system CA TrustManager and HostnameVerifier.
                // Never accept self-signed certificates or custom pins here.
            }
            opened.instanceFollowRedirects = false
            opened.useCaches = false
            opened.requestMethod = method
            opened.connectTimeout = connectTimeoutMs
            opened.readTimeout = timeoutMs

            val headersJson = req.optJSONArray("headers")
            if (headersJson != null) {
                for (i in 0 until headersJson.length()) {
                    val pair = headersJson.optJSONArray(i) ?: continue
                    if (pair.length() < 2) continue
                    val name = pair.optString(0, "")
                    val value = pair.optString(1, "")
                    val lower = name.lowercase()
                    if (name.isBlank() || lower in FORBIDDEN_OVERRIDE_HEADERS) continue
                    if (!allowCredentials && lower in CREDENTIAL_HEADERS) continue
                    opened.addRequestProperty(name, value)
                }
            }

            if (body.isNotEmpty() && method !in setOf("GET", "HEAD")) {
                opened.doOutput = true
                opened.setFixedLengthStreamingMode(body.size)
                opened.outputStream.use { it.write(body) }
            }

            val status = opened.responseCode
            val stream = if (status >= 400) opened.errorStream else opened.inputStream
            val responseBody = ByteArrayOutputStream()
            if (stream != null) {
                stream.use { input ->
                    val buf = ByteArray(8192)
                    var total = 0
                    while (true) {
                        if (revoked.get() || cancelled.get()) {
                            return AndroidHostContracts.errorReply("cancelled", "network request cancelled")
                        }
                        val n = input.read(buf)
                        if (n < 0) break
                        total += n
                        if (total > maxBytes) {
                            return AndroidHostContracts.errorReply(
                                "too_large",
                                "response body exceeded limit $maxBytes",
                            )
                        }
                        responseBody.write(buf, 0, n)
                    }
                }
            }

            val respHeaders = ArrayList<Pair<String, String>>()
            val headerFields = opened.headerFields
            for ((k, values) in headerFields) {
                if (k == null || values == null) continue
                for (v in values) {
                    respHeaders.add(k to v)
                }
            }
            AndroidHostContracts.okNetworkResponse(status, respHeaders, responseBody.toByteArray())
        } catch (t: java.net.SocketTimeoutException) {
            AndroidHostContracts.errorReply("timeout", "HTTP request timed out")
        } catch (t: Throwable) {
            AndroidHostContracts.errorReply("io", t.message ?: t.javaClass.simpleName)
        } finally {
            conn?.disconnect()
        }
    }
}
