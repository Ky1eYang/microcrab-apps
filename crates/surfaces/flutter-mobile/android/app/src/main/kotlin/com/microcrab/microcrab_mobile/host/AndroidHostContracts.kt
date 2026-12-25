package com.microcrab.microcrab_mobile.host

import android.os.Binder
import android.os.IBinder
import android.os.Parcel
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.security.MessageDigest

/**
 * Manual Binder transaction constants and Parcel codecs shared between the
 * trusted host process and `IsolatedL2Service`. Using explicit Binder codes
 * avoids AIDL codegen coupling across pure-Android and Flutter Gradle builds.
 */
object AndroidHostContracts {
    const val PROTOCOL_VERSION = 2
    const val MAX_FRAME_BYTES = 131072
    const val MAX_CHUNK_BYTES = 16384
    const val MAX_PENDING_REQUESTS = 32

    const val WORKSPACE_BROKER_DESCRIPTOR = "com.microcrab.microcrab_mobile.host.IWorkspaceBroker"
    const val NETWORK_BROKER_DESCRIPTOR = "com.microcrab.microcrab_mobile.host.INetworkBroker"
    const val ISOLATED_SERVICE_DESCRIPTOR = "com.microcrab.microcrab_mobile.host.IIsolatedL2Service"

    // Broker reply framing tags (shared with native/android_l2_host/src/jni_bridge.rs)
    const val TAG_OK_BYTES: Byte = 0
    const val TAG_OK_JSON: Byte = 1
    const val TAG_ERROR: Byte = 2

    // IWorkspaceBroker / INetworkBroker transaction codes
    const val TX_BROKER_CALL = IBinder.FIRST_CALL_TRANSACTION + 1

    // IIsolatedL2Service transaction codes
    const val TX_SERVICE_PROBE_ISOLATION = IBinder.FIRST_CALL_TRANSACTION + 1
    const val TX_SERVICE_EXECUTE = IBinder.FIRST_CALL_TRANSACTION + 2
    const val TX_SERVICE_CANCEL = IBinder.FIRST_CALL_TRANSACTION + 3

    fun okBytes(bytes: ByteArray): ByteArray {
        val out = ByteArray(1 + bytes.size)
        out[0] = TAG_OK_BYTES
        System.arraycopy(bytes, 0, out, 1, bytes.size)
        return out
    }

    fun okJson(json: String): ByteArray {
        val payload = json.toByteArray(Charsets.UTF_8)
        val out = ByteArray(1 + payload.size)
        out[0] = TAG_OK_JSON
        System.arraycopy(payload, 0, out, 1, payload.size)
        return out
    }

    fun okNetworkResponse(status: Int, headers: List<Pair<String, String>>, body: ByteArray): ByteArray {
        val meta = JSONObject()
        meta.put("status", status)
        val hdrArr = JSONArray()
        for ((k, v) in headers) {
            hdrArr.put(JSONArray().put(k).put(v))
        }
        meta.put("headers", hdrArr)
        val metaBytes = meta.toString().toByteArray(Charsets.UTF_8)
        val out = ByteArrayOutputStream(5 + metaBytes.size + body.size)
        out.write(TAG_OK_BYTES.toInt())
        out.write(ByteBuffer.allocate(4).putInt(metaBytes.size).array())
        out.write(metaBytes)
        out.write(body)
        return out.toByteArray()
    }

    fun errorReply(code: String, message: String): ByteArray {
        val obj = JSONObject()
            .put("code", code)
            .put("message", sanitizeMessage(message))
        val payload = obj.toString().toByteArray(Charsets.UTF_8)
        val out = ByteArray(1 + payload.size)
        out[0] = TAG_ERROR
        System.arraycopy(payload, 0, out, 1, payload.size)
        return out
    }

    fun sanitizeMessage(message: String, maxBytes: Int = 4096): String {
        val bytes = message.toByteArray(Charsets.UTF_8)
        if (bytes.size <= maxBytes) return message
        var end = maxBytes
        while (end > 0 && (bytes[end].toInt() and 0xC0) == 0x80) {
            end--
        }
        return String(bytes, 0, end, Charsets.UTF_8)
    }

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        val chars = CharArray(digest.size * 2)
        val hex = "0123456789abcdef"
        for (i in digest.indices) {
            val v = digest[i].toInt() and 0xFF
            chars[i * 2] = hex[v ushr 4]
            chars[i * 2 + 1] = hex[v and 0x0F]
        }
        return String(chars)
    }

    fun sha256Hex(text: String): String = sha256Hex(text.toByteArray(Charsets.UTF_8))

    /**
     * Validate a Conversation scope v3 object matching
     * `crates/hosts/protocol/src/scope.rs`.
     */
    fun isValidConversationScope(scope: JSONObject?): Boolean {
        if (scope == null) return false
        if (scope.optInt("scope_version", -1) != 3) return false
        if (scope.optString("scope_kind", "") != "conversation") return false
        if (scope.has("project_id")) return false
        for (key in listOf("binding_id", "backend_id", "conversation_id")) {
            val value = scope.optString(key, "")
            if (value.isBlank() || value.length > 256 || value.contains('\u0000')) {
                return false
            }
        }
        return true
    }

    fun sameConversationScope(a: JSONObject?, b: JSONObject?): Boolean {
        if (!isValidConversationScope(a) || !isValidConversationScope(b)) return false
        return a!!.optString("binding_id") == b!!.optString("binding_id") &&
            a.optString("backend_id") == b.optString("backend_id") &&
            a.optString("conversation_id") == b.optString("conversation_id")
    }

    /**
     * Convert nested Kotlin Map/List/primitives into `org.json` types safely.
     */
    fun toJsonValue(value: Any?): Any? = when (value) {
        null -> JSONObject.NULL
        is JSONObject, is JSONArray, is String, is Number, is Boolean -> value
        is Map<*, *> -> {
            val obj = JSONObject()
            for ((k, v) in value) {
                if (k is String) obj.put(k, toJsonValue(v))
            }
            obj
        }
        is Iterable<*> -> {
            val arr = JSONArray()
            for (item in value) arr.put(toJsonValue(item))
            arr
        }
        is ByteArray -> {
            val arr = JSONArray()
            for (b in value) arr.put(b.toInt() and 0xFF)
            arr
        }
        else -> value.toString()
    }

    /**
     * Convert `org.json` values back into plain Kotlin Maps/Lists/primitives
     * suitable for Flutter MethodChannel or pure-Kotlin callers.
     */
    fun fromJsonValue(value: Any?): Any? = when (value) {
        null, JSONObject.NULL -> null
        is JSONObject -> {
            val map = LinkedHashMap<String, Any?>()
            val keys = value.keys()
            while (keys.hasNext()) {
                val key = keys.next()
                map[key] = fromJsonValue(value.opt(key))
            }
            map
        }
        is JSONArray -> {
            val list = ArrayList<Any?>(value.length())
            for (i in 0 until value.length()) {
                list.add(fromJsonValue(value.opt(i)))
            }
            list
        }
        else -> value
    }

    /**
     * Build a canonical compact JSON string for a `HostDescriptor` matching
     * Rust struct declaration order in `crates/hosts/protocol/src/lib.rs` and
     * `crates/hosts/protocol/src/digest.rs`.
     */
    fun computeDescriptorFingerprint(descriptor: JSONObject): String {
        val toolCaps = jsonStringList(descriptor.optJSONArray("tool_capabilities")).sorted()
        val primitives = jsonStringList(descriptor.optJSONArray("supported_primitives")).sorted()
        val info = descriptor.optJSONObject("info") ?: JSONObject()
        val infoCaps = jsonStringList(info.optJSONArray("capabilities"))

        val sb = StringBuilder()
        sb.append('{')
        sb.append("\"protocol_version\":").append(descriptor.optInt("protocol_version", PROTOCOL_VERSION))
        sb.append(",\"host_id\":").append(jsonQuote(descriptor.optString("host_id", "")))
        sb.append(",\"workspace_id\":").append(jsonQuote(descriptor.optString("workspace_id", "")))
        sb.append(",\"bridge_instance_id\":\"\"")
        sb.append(",\"workspace_root\":").append(jsonQuote(descriptor.optString("workspace_root", "")))
        sb.append(",\"platform\":").append(jsonQuote(descriptor.optString("platform", "")))
        sb.append(",\"info\":{")
        sb.append("\"os_family\":").append(jsonQuote(info.optString("os_family", "unix")))
        sb.append(",\"os\":").append(jsonQuote(info.optString("os", "android")))
        sb.append(",\"arch\":").append(jsonQuote(info.optString("arch", "aarch64")))
        sb.append(",\"shell\":").append(jsonQuote(info.optString("shell", "bashkit")))
        sb.append(",\"path_separator\":").append(jsonQuote(info.optString("path_separator", "/")))
        sb.append(",\"newline\":").append(jsonQuote(info.optString("newline", "\n")))
        sb.append(",\"capabilities\":").append(jsonStringArray(infoCaps))
        val resources = info.optJSONObject("resources")
        if (resources != null) {
            sb.append(",\"resources\":").append(resources.toString())
        }
        val virtualShell = info.optJSONObject("virtual_shell")
        if (virtualShell != null) {
            sb.append(",\"virtual_shell\":").append(virtualShell.toString())
        }
        if (info.has("description") && !info.isNull("description")) {
            sb.append(",\"description\":").append(jsonQuote(info.optString("description", "")))
        }
        sb.append('}')
        sb.append(",\"tool_capabilities\":").append(jsonStringArray(toolCaps))
        sb.append(",\"supported_primitives\":").append(jsonStringArray(primitives))
        sb.append(",\"descriptor_digest\":\"\"")
        sb.append('}')
        return sha256Hex(sb.toString())
    }

    private fun jsonStringList(arr: JSONArray?): List<String> {
        if (arr == null) return emptyList()
        val out = ArrayList<String>(arr.length())
        for (i in 0 until arr.length()) {
            out.add(arr.optString(i, ""))
        }
        return out
    }

    private fun jsonStringArray(values: List<String>): String {
        val sb = StringBuilder()
        sb.append('[')
        for ((i, v) in values.withIndex()) {
            if (i > 0) sb.append(',')
            sb.append(jsonQuote(v))
        }
        sb.append(']')
        return sb.toString()
    }

    private fun jsonQuote(value: String): String = JSONObject.quote(value)

    /**
     * Binder stub helper for synchronous broker calls `(String, ByteArray) -> ByteArray`.
     */
    class BrokerCallBinder(
        private val descriptor: String,
        private val handler: (requestJson: String, data: ByteArray) -> ByteArray,
    ) : Binder() {
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code == INTERFACE_TRANSACTION) {
                reply?.writeString(descriptor)
                return true
            }
            if (code != TX_BROKER_CALL) {
                return super.onTransact(code, data, reply, flags)
            }
            data.enforceInterface(descriptor)
            val requestJson = data.readString() ?: "{}"
            val payload = data.createByteArray() ?: ByteArray(0)
            val response = try {
                handler(requestJson, payload)
            } catch (t: Throwable) {
                errorReply("io", t.message ?: t.javaClass.simpleName)
            }
            reply?.writeNoException()
            reply?.writeByteArray(response)
            return true
        }
    }

    /**
     * Binder proxy helper invoking `BrokerCallBinder` synchronously across processes.
     */
    class BrokerCallProxy(
        private val remote: IBinder,
        private val descriptor: String,
    ) {
        fun call(requestJson: String, payload: ByteArray): ByteArray {
            val data = Parcel.obtain()
            val reply = Parcel.obtain()
            return try {
                data.writeInterfaceToken(descriptor)
                data.writeString(requestJson)
                data.writeByteArray(payload)
                val ok = remote.transact(TX_BROKER_CALL, data, reply, 0)
                if (!ok) {
                    return errorReply("unavailable", "broker binder transaction refused")
                }
                reply.readException()
                reply.createByteArray() ?: errorReply("unavailable", "broker returned null payload")
            } catch (t: Throwable) {
                errorReply("unavailable", "broker binder error: ${t.message ?: t.javaClass.simpleName}")
            } finally {
                reply.recycle()
                data.recycle()
            }
        }
    }

    fun wireError(code: String, message: String): JSONObject =
        JSONObject()
            .put("code", code)
            .put("message", sanitizeMessage(message))

    fun resultOk(value: Any?): JSONObject = JSONObject().put("Ok", toJsonValue(value))
    fun resultErr(code: String, message: String): JSONObject = JSONObject().put("Err", wireError(code, message))

    fun responseFrame(requestId: String, operationId: String, result: JSONObject): JSONObject =
        JSONObject()
            .put("kind", "response")
            .put("request_id", requestId)
            .put("operation_id", operationId)
            .put("result", result)

    fun receiptFrame(requestId: String, receipt: JSONObject?): JSONObject =
        JSONObject()
            .put("kind", "receipt")
            .put("request_id", requestId)
            .put("receipt", receipt ?: JSONObject.NULL)
}
