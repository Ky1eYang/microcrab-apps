package com.microcrab.microcrab_mobile.host.harness

import android.content.Context
import android.os.Process
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.microcrab.microcrab_mobile.host.AndroidHostChannelHandler
import com.microcrab.microcrab_mobile.host.AndroidHostContracts
import com.microcrab.microcrab_mobile.host.AndroidHostSupervisor
import com.microcrab.microcrab_mobile.host.NetworkBrokerImpl
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import java.io.BufferedReader
import java.io.File
import java.io.InputStreamReader
import java.net.InetAddress
import java.net.ServerSocket
import java.util.UUID
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

@RunWith(AndroidJUnit4::class)
class AndroidL2IsolatedHostTest {
    private lateinit var context: Context
    private lateinit var sentinelFile: File
    private lateinit var supervisor: AndroidHostSupervisor
    private lateinit var handler: AndroidHostChannelHandler

    private val profileId = "test-profile"
    private val ownerId = "test-owner"
    private lateinit var workspaceId: String
    private lateinit var lease: String
    private lateinit var scope: Map<String, Any?>

    @Before
    fun setUp() {
        context = InstrumentationRegistry.getInstrumentation().targetContext
        sentinelFile = File(context.filesDir, "sentinel.txt")
        sentinelFile.writeText("SECRET_SENTINEL_UNTOUCHED", Charsets.UTF_8)
        supervisor = AndroidHostSupervisor(context)
        handler = AndroidHostChannelHandler(context, supervisor)
        workspaceId = "ws-${UUID.randomUUID().toString().replace("-", "").take(12)}"
        lease = UUID.randomUUID().toString()
        scope = linkedMapOf(
            "scope_version" to 3,
            "scope_kind" to "conversation",
            "binding_id" to "bind-test",
            "backend_id" to "backend-test",
            "conversation_id" to "conv-test",
        )
    }

    private fun callHandler(method: String, args: Map<String, Any?>): Any? {
        val latch = CountDownLatch(1)
        var outcome: Result<Any?>? = null
        handler.handle(method, args) { result ->
            outcome = result
            latch.countDown()
        }
        assertTrue("handler callback timed out for $method", latch.await(30, TimeUnit.SECONDS))
        return outcome!!.getOrThrow()
    }

    @Suppress("UNCHECKED_CAST")
    private fun sendFrame(frame: Map<String, Any?>): List<Map<String, Any?>> {
        val res = callHandler(
            "handleHostFrame",
            linkedMapOf(
                "profileId" to profileId,
                "ownerId" to ownerId,
                "workspaceId" to workspaceId,
                "leaseGeneration" to lease,
                "scope" to scope,
                "frame" to frame,
            ),
        )
        return res as List<Map<String, Any?>>
    }

    private fun runShell(command: String, timeoutMs: Long = 20_000L): Triple<Int?, String, String> {
        val launchOp = "op-launch-${UUID.randomUUID()}"
        val launchFrames = sendFrame(
            linkedMapOf(
                "kind" to "request",
                "request_id" to "req-${UUID.randomUUID()}",
                "operation_id" to launchOp,
                "lease_generation" to lease,
                "remaining_budget_ms" to timeoutMs,
                "method" to linkedMapOf(
                    "method" to "shell_launch",
                    "params" to linkedMapOf(
                        "command" to command,
                        "cwd" to "/",
                        "output_bytes" to 65536,
                    ),
                ),
            ),
        )
        val launchResp = launchFrames.last()["result"] as Map<*, *>
        assertTrue("shell_launch failed: $launchResp", launchResp.containsKey("Ok"))
        val handle = ((launchResp["Ok"] as Map<*, *>)["handle"] as Number).toInt()

        val waitFrames = sendFrame(
            linkedMapOf(
                "kind" to "request",
                "request_id" to "req-${UUID.randomUUID()}",
                "operation_id" to "op-wait-${UUID.randomUUID()}",
                "lease_generation" to lease,
                "remaining_budget_ms" to timeoutMs,
                "method" to linkedMapOf(
                    "method" to "process_wait",
                    "params" to linkedMapOf("handle" to handle),
                ),
            ),
        )
        val waitResp = waitFrames.last()["result"] as Map<*, *>
        assertTrue("process_wait failed: $waitResp", waitResp.containsKey("Ok"))
        val exitCode = ((waitResp["Ok"] as Map<*, *>)["code"] as? Number)?.toInt()

        val readFrames = sendFrame(
            linkedMapOf(
                "kind" to "request",
                "request_id" to "req-${UUID.randomUUID()}",
                "operation_id" to "op-read-${UUID.randomUUID()}",
                "lease_generation" to lease,
                "remaining_budget_ms" to 5_000L,
                "method" to linkedMapOf(
                    "method" to "shell_read",
                    "params" to linkedMapOf(
                        "handle" to handle,
                        "from" to linkedMapOf("stdout" to 0, "stderr" to 0),
                    ),
                ),
            ),
        )
        val readOk = (readFrames.last()["result"] as Map<*, *>)["Ok"] as Map<*, *>
        val stdout = readOk["stdout"] as? String ?: ""
        val stderr = readOk["stderr"] as? String ?: ""

        // Release handle cleanly
        sendFrame(
            linkedMapOf(
                "kind" to "request",
                "request_id" to "req-${UUID.randomUUID()}",
                "operation_id" to "op-rel-${UUID.randomUUID()}",
                "lease_generation" to lease,
                "remaining_budget_ms" to 5_000L,
                "method" to linkedMapOf(
                    "method" to "process_release",
                    "params" to linkedMapOf("handle" to handle),
                ),
            ),
        )
        return Triple(exitCode, stdout, stderr)
    }

    @Test
    fun test01_isolationProbeDeniesFilesSocketsDnsAndLoadsBashkit() {
        @Suppress("UNCHECKED_CAST")
        val probe = callHandler(
            "probeIsolation",
            linkedMapOf("sentinelPath" to sentinelFile.absolutePath),
        ) as Map<String, Any?>

        val isolated = probe["isolated"] as Boolean
        val isolatedUid = (probe["isolatedUid"] as Number).toInt()
        val appUid = (probe["appUid"] as Number).toInt()
        val directFileDenied = probe["directFileDenied"] as Boolean
        val directSocketDenied = probe["directSocketDenied"] as Boolean
        val directDnsDenied = probe["directDnsDenied"] as Boolean
        val builtinCount = (probe["builtinCount"] as Number).toInt()
        val nativeError = probe["nativeError"]

        assertTrue("Expected Process.isIsolated() == true, got $probe", isolated)
        assertNotEquals("Isolated UID must differ from app UID ($appUid)", appUid, isolatedUid)
        assertTrue("Expected direct sentinel file access denied, got $probe", directFileDenied)
        assertTrue("Expected direct TCP socket (1.1.1.1:443) denied, got $probe", directSocketDenied)
        assertTrue("Expected direct DNS lookup denied, got $probe", directDnsDenied)
        assertTrue("Expected native Bashkit builtins > 0, nativeError=$nativeError, probe=$probe", builtinCount > 0)
        assertEquals("SECRET_SENTINEL_UNTOUCHED", sentinelFile.readText(Charsets.UTF_8))
    }

    @Test
    fun test02_pipelineThroughBinderWorkspaceBrokerAndTraversalDenied() {
        @Suppress("UNCHECKED_CAST")
        val prepared = callHandler(
            "prepareWorkspace",
            linkedMapOf(
                "profileId" to profileId,
                "ownerId" to ownerId,
                "workspaceId" to workspaceId,
            ),
        ) as Map<String, Any?>
        val wsRoot = File(prepared["workspaceRoot"] as String)
        File(wsRoot, "logs").mkdirs()
        File(wsRoot, "reports").mkdirs()
        File(wsRoot, "logs/app.txt").writeText("error z\ninfo\nerror a\n", Charsets.UTF_8)

        val (code, stdout, stderr) = runShell(
            "grep error logs/app.txt | sort | head -n 10 > reports/errors.txt",
        )
        assertEquals("pipeline failed: stdout=$stdout stderr=$stderr", 0, code)
        assertEquals(
            "error a\nerror z\n",
            File(wsRoot, "reports/errors.txt").readText(Charsets.UTF_8),
        )

        // Verify sentinel file is unreachable and unmodified by traversal attempts
        val (catCode, catOut, _) = runShell("cat ../sentinel.txt")
        assertNotEquals("cat ../sentinel.txt must fail", 0, catCode)
        assertFalse("cat must not leak sentinel", catOut.contains("SECRET_SENTINEL_UNTOUCHED"))

        val (absCatCode, absCatOut, _) = runShell("cat ${sentinelFile.absolutePath}")
        assertNotEquals("direct absolute sentinel path must fail", 0, absCatCode)
        assertFalse("must not leak sentinel", absCatOut.contains("SECRET_SENTINEL_UNTOUCHED"))

        runShell("echo bad > /../sentinel.txt")
        assertEquals("SECRET_SENTINEL_UNTOUCHED", sentinelFile.readText(Charsets.UTF_8))
    }

    @Test
    fun test03_brokeredHttpPolicyAllowDenyRedirectCookiesAndRevoke() {
        val seenHeaders = CopyOnWriteArrayList<String>()
        val server = ServerSocket(0, 8, InetAddress.getByName("127.0.0.1"))
        val port = server.localPort
        val deniedRedirectServer = ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"))
        val deniedPort = deniedRedirectServer.localPort
        val stopServer = AtomicBoolean(false)
        val serverThread = Thread {
            while (!stopServer.get()) {
                try {
                    val sock = server.accept()
                    sock.use { s ->
                        val reader = BufferedReader(InputStreamReader(s.getInputStream()))
                        val requestLine = reader.readLine() ?: return@use
                        while (true) {
                            val line = reader.readLine() ?: break
                            if (line.isEmpty()) break
                            seenHeaders.add(line)
                        }
                        val out = s.getOutputStream()
                        val response = when {
                            requestLine.contains(" /ok ") ->
                                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nbroker-ok"
                            requestLine.contains(" /redirect-denied ") ->
                                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:$deniedPort/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            else ->
                                "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret"
                        }
                        out.write(response.toByteArray(Charsets.UTF_8))
                        out.flush()
                    }
                } catch (_: Throwable) {
                    if (stopServer.get()) break
                }
            }
        }.apply { isDaemon = true; start() }

        try {
            // 1) Explicit test allowlist permits the exact local responder and strips Cookie/Authorization.
            supervisor.networkBrokerFactory = {
                NetworkBrokerImpl(
                    testLoopbackAllowlist = NetworkBrokerImpl.TestLoopbackAllowlist(
                        allowedAuthorities = setOf("127.0.0.1:$port"),
                    ),
                )
            }
            val (okCode, okOut, okErr) = runShell(
                "curl -H 'Cookie: sid=secret' -H 'Authorization: Bearer tok' -H 'X-Safe: yes' http://127.0.0.1:$port/ok",
            )
            assertEquals("brokered curl failed: out=$okOut err=$okErr", 0, okCode)
            assertEquals("broker-ok", okOut.trim())
            assertTrue(
                "Cookie header must be stripped, saw=$seenHeaders",
                seenHeaders.none { it.startsWith("Cookie:", ignoreCase = true) },
            )
            assertTrue(
                "Authorization header must be stripped, saw=$seenHeaders",
                seenHeaders.none { it.startsWith("Authorization:", ignoreCase = true) },
            )
            assertTrue(
                "X-Safe header should pass through, saw=$seenHeaders",
                seenHeaders.any { it.startsWith("X-Safe:", ignoreCase = true) && it.contains("yes") },
            )

            // 2) Redirect from allowlisted port to a non-allowlisted loopback port MUST be denied per-hop!
            val (redirCode, redirOut, redirErr) = runShell(
                "curl -L http://127.0.0.1:$port/redirect-denied",
            )
            assertNotEquals("redirect to non-allowlisted loopback must fail: out=$redirOut err=$redirErr", 0, redirCode)
            assertFalse("redirect target body must not leak", redirOut.contains("secret"))

            // 3) Default production policy (null test allowlist) rejects loopback and private IP destinations.
            supervisor.networkBrokerFactory = { NetworkBrokerImpl() }
            val (denyLoopCode, denyLoopOut, _) = runShell("curl http://127.0.0.1:$port/ok")
            assertNotEquals("default policy must deny loopback", 0, denyLoopCode)
            assertFalse("loopback body leaked", denyLoopOut.contains("broker-ok"))

            val (denyPrivCode, _, _) = runShell("curl http://10.0.0.1/deny")
            assertNotEquals("default policy must deny RFC1918", 0, denyPrivCode)

            // 4) Direct check: revoked broker always fails closed.
            val revoked = AtomicBoolean(true)
            val cancelled = AtomicBoolean(false)
            val broker = NetworkBrokerImpl(
                testLoopbackAllowlist = NetworkBrokerImpl.TestLoopbackAllowlist(
                    allowedAuthorities = setOf("127.0.0.1:$port"),
                ),
            )
            val reply = broker.executeHop(
                JSONObject()
                    .put("method", "GET")
                    .put("url", "http://127.0.0.1:$port/ok")
                    .put("max_response_bytes", 1024)
                    .toString(),
                ByteArray(0),
                revoked,
                cancelled,
            )
            assertEquals(AndroidHostContracts.TAG_ERROR, reply[0])
        } finally {
            stopServer.set(true)
            server.close()
            deniedRedirectServer.close()
            serverThread.join(2000)
        }
    }

    @Test
    fun test04_forcedCancelCleansUpAndSettleUnknownNeverReplays() {
        val opId = "op-cancel-${UUID.randomUUID()}"
        val launchFrames = sendFrame(
            linkedMapOf(
                "kind" to "request",
                "request_id" to "req-cancel-${UUID.randomUUID()}",
                "operation_id" to opId,
                "lease_generation" to lease,
                "remaining_budget_ms" to 30_000L,
                "method" to linkedMapOf(
                    "method" to "shell_launch",
                    "params" to linkedMapOf(
                        "command" to "i=0; while [ \$i -lt 50000 ]; do i=\$((i+1)); done; echo finished",
                        "cwd" to "/",
                        "output_bytes" to 65536,
                    ),
                ),
            ),
        )
        val launchOk = (launchFrames.last()["result"] as Map<*, *>)["Ok"] as Map<*, *>
        val handle = (launchOk["handle"] as Number).toInt()

        @Suppress("UNCHECKED_CAST")
        val cancelResult = callHandler(
            "cancelExecution",
            linkedMapOf(
                "profileId" to profileId,
                "ownerId" to ownerId,
                "workspaceId" to workspaceId,
                "handle" to handle,
            ),
        ) as Map<String, Any?>
        assertEquals(true, cancelResult["cancelled"])

        // Verify durable intent -> settle_unknown -> failed_unknown without replaying
        val ws = supervisor.prepareWorkspace(profileId, ownerId, workspaceId)
        val scopeJson = AndroidHostContracts.toJsonValue(scope) as JSONObject
        val pendingOp = "op-interrupted-${UUID.randomUUID()}"
        val pendingDigest = AndroidHostContracts.sha256Hex("""{"method":"write","params":{"path":"/never-replayed.txt"}}""")
        ws.broker.recordIntent(pendingOp, pendingDigest, scopeJson)

        val settleFrames = sendFrame(
            linkedMapOf(
                "kind" to "request",
                "request_id" to "req-settle-${UUID.randomUUID()}",
                "operation_id" to "op-settle-${UUID.randomUUID()}",
                "lease_generation" to lease,
                "remaining_budget_ms" to 5_000L,
                "method" to linkedMapOf(
                    "method" to "settle_unknown",
                    "params" to linkedMapOf(
                        "operation_id" to pendingOp,
                        "payload_digest" to pendingDigest,
                        "scope" to scope,
                    ),
                ),
            ),
        )
        val settleOk = (settleFrames.last()["result"] as Map<*, *>)["Ok"] as Map<*, *>
        val settledState = settleOk["state"] as Map<*, *>
        assertEquals("failed_unknown", settledState["state"])
        val settledResult = settledState["result"] as Map<*, *>
        assertEquals(true, settledResult["effects_may_have_occurred"])
        assertFalse(
            "settle_unknown must never replay the write payload",
            File(ws.broker.workspaceRoot, "never-replayed.txt").exists(),
        )
        assertNotNull(ws.broker.getReceipt(pendingOp))
    }
}
