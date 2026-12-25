package com.microcrab.microcrab_mobile.host

/**
 * Callback implemented inside the isolated process to forward synchronous
 * workspace and network broker calls from Rust/Bashkit over Binder to the
 * trusted host process.
 */
interface NativeBridgeCallback {
    /**
     * Binary protocol:
     * - Returns byte[0] == 0: OK, bytes[1..] = raw payload bytes (read_range).
     * - Returns byte[0] == 1: OK, bytes[1..] = UTF-8 JSON payload.
     * - Returns byte[0] == 2: ERROR, bytes[1..] = UTF-8 JSON {"code":"...","message":"..."}.
     */
    fun onWorkspaceCall(requestJson: String, data: ByteArray): ByteArray

    /**
     * Binary protocol:
     * - Returns byte[0] == 0: OK, bytes[1..4] = big-endian int metaLen,
     *   bytes[5..5+metaLen) = UTF-8 JSON {"status":200,"headers":[["k","v"]]},
     *   bytes[5+metaLen..] = raw response body.
     * - Returns byte[0] == 2: ERROR, bytes[1..] = UTF-8 JSON {"code":"...","message":"..."}.
     */
    fun onNetworkCall(requestJson: String, body: ByteArray): ByteArray
}

/**
 * JNI entrypoint for `libmicrocrab_android_l2.so`.
 * Loaded only inside `IsolatedL2Service` (`android:isolatedProcess="true"`).
 */
object NativeL2Bridge {
    @Volatile
    private var loaded: Boolean = false

    @Volatile
    private var loadError: Throwable? = null

    fun ensureLoaded() {
        if (loaded) return
        synchronized(this) {
            if (loaded) return
            try {
                System.loadLibrary("microcrab_android_l2")
                loaded = true
                loadError = null
            } catch (t: Throwable) {
                loadError = t
                throw t
            }
        }
    }

    fun getLoadError(): Throwable? = loadError

    @JvmStatic
    external fun nativeBuiltinCount(): Int

    @JvmStatic
    external fun nativeExecuteCommand(
        executionId: Long,
        script: String,
        cwd: String,
        limitsJson: String,
        callback: NativeBridgeCallback,
    ): String

    @JvmStatic
    external fun nativeCancelExecution(executionId: Long): Boolean
}
