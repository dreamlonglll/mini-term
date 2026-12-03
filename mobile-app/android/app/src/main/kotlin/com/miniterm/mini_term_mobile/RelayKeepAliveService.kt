package com.miniterm.mini_term_mobile

import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat

/**
 * 「后台保持连接」前台服务：自己不做任何网络工作，只把进程钉成前台优先级，
 * 让进程内的 Rust 中转连接与 Dart isolate（[EngineHolder]）在 App 切后台 / 锁屏 / 划掉后继续活着，
 * 告警由 Dart 照常经 [AlertNotifications] 发出。
 *
 * - 类型用 `specialUse`（Android 14+ 必须声明类型；`dataSync` 在 Android 15 有每日 6 小时上限）；
 * - `START_NOT_STICKY`：进程被系统回收后不空跑一个没有引擎的服务，等用户再打开 App 由 Dart 重新拉起；
 * - 只能在 App 位于前台时启动（Android 12+ 后台启动前台服务会抛异常），所以由 Dart 在界面可见时调用；
 *   运行中改文案直接按同一 id 重发通知，不再 `startForegroundService`。
 */
class RelayKeepAliveService : Service() {
    companion object {
        const val EXTRA_TITLE = "title"
        const val EXTRA_TEXT = "text"
        const val EXTRA_CHANNEL_NAME = "channelName"

        @Volatile
        var running: Boolean = false
            private set

        fun start(
            context: Context,
            title: String,
            text: String,
            channelName: String,
        ): Boolean {
            AlertNotifications.ensureChannel(
                context,
                AlertNotifications.CHANNEL_KEEP_ALIVE,
                channelName,
                null,
            )
            val intent = Intent(context, RelayKeepAliveService::class.java).apply {
                putExtra(EXTRA_TITLE, title)
                putExtra(EXTRA_TEXT, text)
                putExtra(EXTRA_CHANNEL_NAME, channelName)
            }
            return try {
                ContextCompat.startForegroundService(context, intent)
                true
            } catch (_: Throwable) {
                // ForegroundServiceStartNotAllowedException（后台调用）等：交给 Dart 下次回到前台再试
                false
            }
        }

        fun update(context: Context, title: String, text: String): Boolean {
            if (!running) return false
            return try {
                NotificationManagerCompat.from(context).notify(
                    AlertNotifications.KEEP_ALIVE_NOTIFICATION_ID,
                    AlertNotifications.buildKeepAlive(context, title, text),
                )
                true
            } catch (_: SecurityException) {
                false
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, RelayKeepAliveService::class.java))
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val title = intent?.getStringExtra(EXTRA_TITLE) ?: "mini-term"
        val text = intent?.getStringExtra(EXTRA_TEXT) ?: ""
        val notification = AlertNotifications.buildKeepAlive(this, title, text)
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startForeground(
                    AlertNotifications.KEEP_ALIVE_NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
                )
            } else {
                startForeground(AlertNotifications.KEEP_ALIVE_NOTIFICATION_ID, notification)
            }
            running = true
        } catch (_: Throwable) {
            running = false
            stopSelf()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        running = false
        super.onDestroy()
    }
}
