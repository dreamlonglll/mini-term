package com.miniterm.mini_term_mobile

import android.content.Context
import io.flutter.embedding.engine.FlutterEngine

/**
 * 进程级 FlutterEngine 与其原生通道宿主。
 *
 * 默认情况下 FlutterActivity 自建引擎、随 Activity 一起销毁：用户从最近任务里划掉 App 时 Dart
 * isolate 跟着没了，Rust 核心的连接也随 opaque 句柄释放 —— 开着「后台保持连接」也收不到任何通知。
 * 改由这里持有引擎后，Activity 只是挂上 / 摘下它（[MainActivity.provideFlutterEngine]，宿主提供的
 * 引擎 FlutterActivity 默认不销毁），进程活着 Dart 就活着；进程被系统回收时一切照旧从冷启动开始。
 *
 * 只在主线程访问（Activity 生命周期回调里）。
 */
object EngineHolder {
    private var engine: FlutterEngine? = null
    private var host: NativeHost? = null

    fun obtainEngine(context: Context): FlutterEngine {
        engine?.let { return it }
        // 构造时自动注册 GeneratedPluginRegistrant 里的插件（automaticallyRegisterPlugins 默认 true）；
        // Dart 入口由首个挂上来的 FlutterActivity 执行（引擎尚未运行 Dart 时才执行）。
        val created = FlutterEngine(context.applicationContext)
        engine = created
        return created
    }

    /** 每个引擎只建一个通道宿主：Activity 重建时复用，Dart 侧已建立的事件流订阅不断。 */
    fun obtainHost(context: Context, engine: FlutterEngine): NativeHost {
        host?.let { existing ->
            if (existing.isBoundTo(engine)) return existing
        }
        val created = NativeHost(context.applicationContext, engine)
        host = created
        return created
    }

    fun currentHost(): NativeHost? = host
}
