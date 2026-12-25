package com.microcrab.microcrab_mobile

import com.microcrab.microcrab_mobile.host.AndroidHostChannelHandler
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        val hostHandler = AndroidHostChannelHandler(applicationContext)
        MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "com.microcrab/android_host",
        ).setMethodCallHandler { call, result ->
            hostHandler.handle(call.method, call.arguments) { outcome ->
                runOnUiThread {
                    outcome.fold(
                        onSuccess = { value -> result.success(value) },
                        onFailure = { error ->
                            result.error("android_host_error", error.message, null)
                        },
                    )
                }
            }
        }
    }
}
