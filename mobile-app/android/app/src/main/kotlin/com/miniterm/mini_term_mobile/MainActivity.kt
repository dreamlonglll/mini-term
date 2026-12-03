package com.miniterm.mini_term_mobile

import android.content.Context
import android.content.Intent
import android.os.Bundle
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine

/**
 * 只是一层壳：引擎与原生通道都在进程级（[EngineHolder] / [NativeHost]），这里只负责
 * 把自己挂上引擎、把收到的深链交给宿主、转交运行时权限结果。
 *
 * 引擎由 [provideFlutterEngine] 提供 → FlutterActivity 视为宿主托管、`onDestroy` 时不销毁它
 * （见 `FlutterActivity.shouldDestroyEngineWithHost`）：从最近任务里划掉后，开着「后台保持连接」的
 * 进程里 Dart 与中转连接照常运行，再点开 App 是挂回同一个引擎、界面状态原样还在。
 */
class MainActivity : FlutterActivity() {
    private var host: NativeHost? = null

    override fun provideFlutterEngine(context: Context): FlutterEngine =
        EngineHolder.obtainEngine(context)

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        val bound = EngineHolder.obtainHost(applicationContext, flutterEngine)
        bound.attachActivity(this)
        host = bound
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // super.onCreate 期间已挂上引擎并 configureFlutterEngine，宿主就绪
        extractSupportedDeepLink(intent)?.let { url ->
            (host ?: EngineHolder.currentHost())?.deliverLink(url)
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        val url = extractSupportedDeepLink(intent) ?: return
        (host ?: EngineHolder.currentHost())?.deliverLink(url)
    }

    override fun onResume() {
        super.onResume()
        host?.attachActivity(this)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        host?.onRequestPermissionsResult(requestCode, grantResults)
    }

    override fun onDestroy() {
        host?.detachActivity(this)
        host = null
        super.onDestroy()
    }

    private fun extractSupportedDeepLink(intent: Intent?): String? {
        if (intent == null || intent.action != Intent.ACTION_VIEW) return null
        val data = intent.data ?: return null
        val scheme = data.scheme?.lowercase() ?: return null
        return if (scheme == "miniterm" || scheme == "http" || scheme == "https") {
            data.toString()
        } else {
            null
        }
    }
}
