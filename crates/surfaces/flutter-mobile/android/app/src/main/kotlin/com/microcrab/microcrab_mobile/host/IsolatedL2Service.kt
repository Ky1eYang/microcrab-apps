package com.microcrab.microcrab_mobile.host

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.Parcel
import android.os.Process
import org.json.JSONObject
import java.io.FileInputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket

/**
 * Isolated Android worker service (`android:isolatedProcess="true"`,
 * `android:exported="false"`).
 *
 * Runs with a distinct ephemeral isolated UID where Android SELinux/network
 * policy denies direct access to app-private files, direct TCP sockets, and
 * DNS lookups. Every workspace and HTTP operation must cross the provided
 * Binder proxies back into the trusted host process.
 */
class IsolatedL2Service : Service() {
    private val binder = IsolatedBinder()

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onDestroy() {
        super.onDestroy()
    }

    private class IsolatedBinder : Binder() {
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code == INTERFACE_TRANSACTION) {
                reply?.writeString(AndroidHostContracts.ISOLATED_SERVICE_DESCRIPTOR)
                return true
            }
            return when (code) {
                AndroidHostContracts.TX_SERVICE_PROBE_ISOLATION -> {
                    data.enforceInterface(AndroidHostContracts.ISOLATED_SERVICE_DESCRIPTOR)
                    val sentinelPath = data.readString() ?: ""
                    val resultJson = runIsolationProbe(sentinelPath)
                    reply?.writeNoException()
                    reply?.writeString(resultJson)
                    true
                }
                AndroidHostContracts.TX_SERVICE_EXECUTE -> {
                    data.enforceInterface(AndroidHostContracts.ISOLATED_SERVICE_DESCRIPTOR)
                    val executionId = data.readLong()
                    val script = data.readString() ?: ""
                    val cwd = data.readString() ?: "/"
                    val limitsJson = data.readString() ?: "{}"
                    val workspaceBinder = data.readStrongBinder()
                    val networkBinder = data.readStrongBinder()
                    val resultJson = runExecute(
                        executionId = executionId,
                        script = script,
                        cwd = cwd,
                        limitsJson = limitsJson,
                        workspaceBinder = workspaceBinder,
                        networkBinder = networkBinder,
                    )
                    reply?.writeNoException()
                    reply?.writeString(resultJson)
                    true
                }
                AndroidHostContracts.TX_SERVICE_CANCEL -> {
                    data.enforceInterface(AndroidHostContracts.ISOLATED_SERVICE_DESCRIPTOR)
                    val executionId = data.readLong()
                    val cancelled = try {
                        NativeL2Bridge.ensureLoaded()
                        NativeL2Bridge.nativeCancelExecution(executionId)
                    } catch (_: Throwable) {
                        false
                    }
                    reply?.writeNoException()
                    reply?.writeInt(if (cancelled) 1 else 0)
                    true
                }
                else -> super.onTransact(code, data, reply, flags)
            }
        }

        private fun runIsolationProbe(sentinelPath: String): String {
            val isolated = try {
                Process.isIsolated()
            } catch (_: Throwable) {
                false
            }
            val uid = Process.myUid()

            var directFileDenied = false
            var directFileError: String? = null
            if (sentinelPath.isNotEmpty()) {
                try {
                    FileInputStream(sentinelPath).use { input ->
                        input.read()
                    }
                    // If opening succeeded, isolation failed.
                    directFileDenied = false
                } catch (t: Throwable) {
                    directFileDenied = true
                    directFileError = "${t.javaClass.simpleName}: ${t.message}"
                }
            } else {
                directFileDenied = true
            }

            var directSocketDenied = false
            var directSocketError: String? = null
            try {
                Socket().use { socket ->
                    socket.connect(InetSocketAddress("1.1.1.1", 443), 2000)
                }
                directSocketDenied = false
            } catch (t: Throwable) {
                directSocketDenied = true
                directSocketError = "${t.javaClass.simpleName}: ${t.message}"
            }

            var directDnsDenied = false
            var directDnsError: String? = null
            try {
                val addrs = InetAddress.getAllByName("example.com")
                directDnsDenied = addrs.isEmpty()
            } catch (t: Throwable) {
                directDnsDenied = true
                directDnsError = "${t.javaClass.simpleName}: ${t.message}"
            }

            var builtinCount = 0
            var nativeError: String? = null
            try {
                NativeL2Bridge.ensureLoaded()
                builtinCount = NativeL2Bridge.nativeBuiltinCount()
            } catch (t: Throwable) {
                nativeError = "${t.javaClass.simpleName}: ${t.message}"
            }

            return JSONObject()
                .put("isolated", isolated)
                .put("isolatedUid", uid)
                .put("directFileDenied", directFileDenied)
                .put("directFileError", directFileError ?: JSONObject.NULL)
                .put("directSocketDenied", directSocketDenied)
                .put("directSocketError", directSocketError ?: JSONObject.NULL)
                .put("directDnsDenied", directDnsDenied)
                .put("directDnsError", directDnsError ?: JSONObject.NULL)
                .put("builtinCount", builtinCount)
                .put("nativeError", nativeError ?: JSONObject.NULL)
                .toString()
        }

        private fun runExecute(
            executionId: Long,
            script: String,
            cwd: String,
            limitsJson: String,
            workspaceBinder: IBinder?,
            networkBinder: IBinder?,
        ): String {
            return try {
                NativeL2Bridge.ensureLoaded()
                val wsProxy = workspaceBinder?.let {
                    AndroidHostContracts.BrokerCallProxy(it, AndroidHostContracts.WORKSPACE_BROKER_DESCRIPTOR)
                }
                val netProxy = networkBinder?.let {
                    AndroidHostContracts.BrokerCallProxy(it, AndroidHostContracts.NETWORK_BROKER_DESCRIPTOR)
                }
                val callback = object : NativeBridgeCallback {
                    override fun onWorkspaceCall(requestJson: String, data: ByteArray): ByteArray {
                        return wsProxy?.call(requestJson, data)
                            ?: AndroidHostContracts.errorReply("unavailable", "workspace binder missing")
                    }

                    override fun onNetworkCall(requestJson: String, body: ByteArray): ByteArray {
                        return netProxy?.call(requestJson, body)
                            ?: AndroidHostContracts.errorReply("unavailable", "network binder missing")
                    }
                }
                NativeL2Bridge.nativeExecuteCommand(
                    executionId = executionId,
                    script = script,
                    cwd = cwd,
                    limitsJson = limitsJson,
                    callback = callback,
                )
            } catch (t: Throwable) {
                JSONObject()
                    .put("exit_code", 1)
                    .put("stdout", "")
                    .put("stderr", "${t.javaClass.simpleName}: ${t.message}\n")
                    .put("cancelled", false)
                    .put("timed_out", false)
                    .put("error", "${t.javaClass.simpleName}: ${t.message}")
                    .toString()
            }
        }
    }
}
