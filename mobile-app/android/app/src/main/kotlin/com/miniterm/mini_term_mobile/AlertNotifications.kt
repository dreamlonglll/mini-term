package com.miniterm.mini_term_mobile

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat

/**
 * 系统通知的两条渠道与发 / 撤：
 * - [CHANNEL_ALERTS]：AI 任务完成 / 等你处理（高优先级，横幅弹出）；
 * - [CHANNEL_KEEP_ALIVE]：后台保持连接的常驻通知（最低优先级，不响不弹）。
 *
 * 渠道名由 Dart 侧按 App 内语言传入，每次发通知前 `createNotificationChannel` 一次 ——
 * 同 id 重复创建只会更新名称与描述，用户改过的重要性 / 声音不受影响。
 */
object AlertNotifications {
    const val CHANNEL_ALERTS = "mt_ai_alerts"
    const val CHANNEL_KEEP_ALIVE = "mt_keep_alive"

    /** 常驻通知的固定 id；Dart 侧的告警 id 恒带 0x10000 位，不会撞上它。 */
    const val KEEP_ALIVE_NOTIFICATION_ID = 1

    fun ensureChannel(
        context: Context,
        channelId: String,
        name: String,
        description: String?,
    ) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        val importance = if (channelId == CHANNEL_KEEP_ALIVE) {
            NotificationManager.IMPORTANCE_MIN
        } else {
            NotificationManager.IMPORTANCE_HIGH
        }
        val channel = NotificationChannel(channelId, name, importance).apply {
            if (!description.isNullOrBlank()) this.description = description
            if (channelId == CHANNEL_KEEP_ALIVE) {
                setShowBadge(false)
                enableVibration(false)
                setSound(null, null)
            }
        }
        manager.createNotificationChannel(channel)
    }

    /** 当前能否真的弹出通知（Android 13+ 未授予 POST_NOTIFICATIONS 或用户在系统设置关掉时为 false）。 */
    fun enabled(context: Context): Boolean =
        NotificationManagerCompat.from(context).areNotificationsEnabled()

    /**
     * 点通知打开 App 并交出深链：显式指向 [MainActivity]，走与外部 `miniterm://` 深链同一条
     * `extractSupportedDeepLink` 路径（冷启动进 getInitialLink，热启动进事件流）。
     */
    fun openAppIntent(context: Context, requestCode: Int, link: String?): PendingIntent {
        val intent = Intent(context, MainActivity::class.java).apply {
            if (!link.isNullOrBlank()) {
                action = Intent.ACTION_VIEW
                data = Uri.parse(link)
            }
            addFlags(
                Intent.FLAG_ACTIVITY_NEW_TASK or
                    Intent.FLAG_ACTIVITY_CLEAR_TOP or
                    Intent.FLAG_ACTIVITY_SINGLE_TOP,
            )
        }
        return PendingIntent.getActivity(
            context,
            requestCode,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    fun showAlert(
        context: Context,
        id: Int,
        title: String,
        body: String,
        link: String?,
        channelName: String,
        channelDescription: String?,
    ): Boolean {
        if (!enabled(context)) return false
        ensureChannel(context, CHANNEL_ALERTS, channelName, channelDescription)
        val notification = NotificationCompat.Builder(context, CHANNEL_ALERTS)
            .setSmallIcon(R.drawable.ic_stat_notify)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setCategory(NotificationCompat.CATEGORY_STATUS)
            .setAutoCancel(true)
            .setOnlyAlertOnce(false)
            .setContentIntent(openAppIntent(context, id, link))
            .build()
        return try {
            NotificationManagerCompat.from(context).notify(id, notification)
            true
        } catch (_: SecurityException) {
            false
        }
    }

    fun cancel(context: Context, id: Int) {
        NotificationManagerCompat.from(context).cancel(id)
    }

    /** 撤掉全部告警通知，常驻通知（前台服务持有）不动。 */
    fun cancelAllAlerts(context: Context) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            for (sbn in manager.activeNotifications) {
                if (sbn.id != KEEP_ALIVE_NOTIFICATION_ID) {
                    manager.cancel(sbn.tag, sbn.id)
                }
            }
        }
    }

    fun buildKeepAlive(context: Context, title: String, text: String): android.app.Notification =
        NotificationCompat.Builder(context, CHANNEL_KEEP_ALIVE)
            .setSmallIcon(R.drawable.ic_stat_notify)
            .setContentTitle(title)
            .setContentText(text)
            .setOngoing(true)
            .setShowWhen(false)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(openAppIntent(context, KEEP_ALIVE_NOTIFICATION_ID, null))
            .build()
}
