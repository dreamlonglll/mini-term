package com.miniterm.mini_term_mobile

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Matrix
import android.media.ExifInterface
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.Settings
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.EventChannel
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.lang.ref.WeakReference
import java.security.MessageDigest
import java.util.concurrent.Executors
import kotlin.math.max
import kotlin.math.roundToInt

/**
 * 原生通道宿主，生命周期跟着**引擎**（[EngineHolder]）而不是 Activity：
 * - `MethodChannel('com.miniterm.mini_term_mobile/native')`：外链、图片压缩、应用信息、APK 安装、
 *   系统通知与后台保持连接；
 * - `EventChannel('com.miniterm.mini_term_mobile/events')`：深链与网络变化。
 *
 * Activity 被划掉重建时 Dart 侧的事件流订阅仍是同一条，`onListen` 不会再来一次 —— 所以事件出口
 * （eventSink）必须挂在这里，不能挂在会被销毁的 Activity 上。需要 Activity 的少数调用（运行时权限
 * 弹框）经 [attachActivity] 登记的弱引用拿当前 Activity；其余一律用 application context。
 */
class NativeHost(
    private val appContext: Context,
    private val engine: FlutterEngine,
) {
    companion object {
        private const val METHOD_CHANNEL = "com.miniterm.mini_term_mobile/native"
        private const val EVENT_CHANNEL = "com.miniterm.mini_term_mobile/events"
        private const val COMPRESS_SIZE_THRESHOLD = 2L * 1024L * 1024L
        const val REQUEST_NOTIFICATION_PERMISSION = 0x4D54
    }

    private val worker = Executors.newSingleThreadExecutor()
    private val mainHandler = Handler(Looper.getMainLooper())

    private var activityRef: WeakReference<Activity>? = null
    private var pendingInitialLink: String? = null
    private var eventSink: EventChannel.EventSink? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var lastReportedOnline: Boolean? = null
    private var lastReportedTransport: String? = null
    private var pendingPermissionResult: MethodChannel.Result? = null

    init {
        MethodChannel(engine.dartExecutor.binaryMessenger, METHOD_CHANNEL)
            .setMethodCallHandler { call, result -> onMethodCall(call.method, call, result) }

        EventChannel(engine.dartExecutor.binaryMessenger, EVENT_CHANNEL)
            .setStreamHandler(object : EventChannel.StreamHandler {
                override fun onListen(arguments: Any?, events: EventChannel.EventSink?) {
                    eventSink = events
                    startNetworkMonitor()
                }

                override fun onCancel(arguments: Any?) {
                    stopNetworkMonitor()
                    eventSink = null
                }
            })
    }

    fun isBoundTo(other: FlutterEngine): Boolean = engine === other

    fun attachActivity(activity: Activity) {
        activityRef = WeakReference(activity)
    }

    fun detachActivity(activity: Activity) {
        if (activityRef?.get() === activity) {
            activityRef = null
        }
        // 弹框还没回来 Activity 就没了：按「当前实际状态」收尾，别让 Dart 侧一直等
        pendingPermissionResult?.let { pending ->
            pendingPermissionResult = null
            pending.success(AlertNotifications.enabled(appContext))
        }
    }

    /**
     * Activity 收到一条深链（冷启动的 onCreate 或热启动的 onNewIntent）：Dart 已在监听事件流就直接推，
     * 否则留给 Dart 初始化时的 getInitialLink 取（引擎刚建、Dart 还没跑起来）。
     */
    fun deliverLink(url: String) {
        val sink = eventSink
        if (sink != null) {
            mainHandler.post { sink.success(mapOf("type" to "deepLink", "url" to url)) }
        } else {
            pendingInitialLink = url
        }
    }

    fun onRequestPermissionsResult(requestCode: Int, grantResults: IntArray) {
        if (requestCode != REQUEST_NOTIFICATION_PERMISSION) return
        val pending = pendingPermissionResult ?: return
        pendingPermissionResult = null
        val granted = grantResults.isNotEmpty() &&
            grantResults[0] == PackageManager.PERMISSION_GRANTED
        pending.success(granted && AlertNotifications.enabled(appContext))
    }

    private fun onMethodCall(
        method: String,
        call: io.flutter.plugin.common.MethodCall,
        result: MethodChannel.Result,
    ) {
        when (method) {
            "openUrl" -> {
                val url = call.argument<String>("url")
                result.success(openExternalUrl(url))
            }
            "getInitialLink" -> {
                val link = pendingInitialLink
                pendingInitialLink = null
                result.success(link)
            }
            "getNetworkOnline" -> {
                result.success(readNetworkSnapshot().first)
            }
            "getAppInfo" -> {
                result.success(readAppInfo())
            }
            "sha256File" -> {
                val path = call.argument<String>("path")
                if (path.isNullOrBlank()) {
                    result.success(null)
                } else {
                    worker.execute {
                        val digest = computeSha256File(path)
                        mainHandler.post { result.success(digest) }
                    }
                }
            }
            "canRequestPackageInstalls" -> {
                result.success(canInstallPackages())
            }
            "openInstallPermissionSettings" -> {
                result.success(openInstallPermissionSettings())
            }
            "installApk" -> {
                val path = call.argument<String>("path")
                if (path.isNullOrBlank()) {
                    result.success(mapOf("status" to "invalidPath", "message" to "APK path is empty"))
                } else {
                    worker.execute {
                        val check = prepareApkInstall(path)
                        mainHandler.post {
                            result.success(check.second?.let { launchApkInstaller(it) } ?: check.first)
                        }
                    }
                }
            }
            "compressImage" -> {
                val inputPath = call.argument<String>("inputPath")
                val outputPath = call.argument<String>("outputPath")
                val maxLongEdge = call.argument<Int>("maxLongEdge") ?: 2048
                val quality = call.argument<Int>("quality") ?: 85
                if (inputPath.isNullOrEmpty() || outputPath.isNullOrEmpty()) {
                    result.success(false)
                } else {
                    worker.execute {
                        val ok = compressImageIfNeeded(
                            inputPath = inputPath,
                            outputPath = outputPath,
                            maxLongEdge = maxLongEdge,
                            quality = quality,
                        )
                        mainHandler.post { result.success(ok) }
                    }
                }
            }

            // ── 系统通知 ──
            "getNotificationsEnabled" -> {
                result.success(AlertNotifications.enabled(appContext))
            }
            "requestNotificationPermission" -> {
                requestNotificationPermission(result)
            }
            "openNotificationSettings" -> {
                result.success(openNotificationSettings())
            }
            "showAlertNotification" -> {
                val id = call.argument<Int>("id")
                val title = call.argument<String>("title")
                val body = call.argument<String>("body") ?: ""
                val link = call.argument<String>("link")
                val channelName = call.argument<String>("channelName") ?: "AI"
                val channelDescription = call.argument<String>("channelDescription")
                if (id == null || title.isNullOrBlank()) {
                    result.success(false)
                } else {
                    result.success(
                        AlertNotifications.showAlert(
                            appContext,
                            id,
                            title,
                            body,
                            link,
                            channelName,
                            channelDescription,
                        ),
                    )
                }
            }
            "cancelAlertNotification" -> {
                call.argument<Int>("id")?.let { AlertNotifications.cancel(appContext, it) }
                result.success(true)
            }
            "cancelAllAlertNotifications" -> {
                AlertNotifications.cancelAllAlerts(appContext)
                result.success(true)
            }

            // ── 后台保持连接 ──
            "startKeepAlive" -> {
                val title = call.argument<String>("title") ?: "mini-term"
                val text = call.argument<String>("text") ?: ""
                val channelName = call.argument<String>("channelName") ?: "mini-term"
                result.success(RelayKeepAliveService.start(appContext, title, text, channelName))
            }
            "updateKeepAlive" -> {
                val title = call.argument<String>("title") ?: "mini-term"
                val text = call.argument<String>("text") ?: ""
                result.success(RelayKeepAliveService.update(appContext, title, text))
            }
            "stopKeepAlive" -> {
                RelayKeepAliveService.stop(appContext)
                result.success(true)
            }
            "isKeepAliveRunning" -> {
                result.success(RelayKeepAliveService.running)
            }
            "isIgnoringBatteryOptimizations" -> {
                result.success(isIgnoringBatteryOptimizations())
            }
            "requestIgnoreBatteryOptimizations" -> {
                result.success(requestIgnoreBatteryOptimizations())
            }
            else -> result.notImplemented()
        }
    }

    // ── 系统通知 / 电池优化 ──────────────────────────────────

    private fun requestNotificationPermission(result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            // 13 以下没有运行时权限：只能看用户有没有在系统设置里关掉
            result.success(AlertNotifications.enabled(appContext))
            return
        }
        if (ContextCompat.checkSelfPermission(appContext, Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        ) {
            result.success(AlertNotifications.enabled(appContext))
            return
        }
        val activity = activityRef?.get()
        if (activity == null || pendingPermissionResult != null) {
            result.success(false)
            return
        }
        pendingPermissionResult = result
        try {
            ActivityCompat.requestPermissions(
                activity,
                arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                REQUEST_NOTIFICATION_PERMISSION,
            )
        } catch (_: Throwable) {
            pendingPermissionResult = null
            result.success(false)
        }
    }

    private fun openNotificationSettings(): Boolean {
        val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
                putExtra(Settings.EXTRA_APP_PACKAGE, appContext.packageName)
            }
        } else {
            Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:${appContext.packageName}"),
            )
        }
        return startSettingsActivity(intent)
    }

    private fun isIgnoringBatteryOptimizations(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return true
        val pm = appContext.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return true
        return try {
            pm.isIgnoringBatteryOptimizations(appContext.packageName)
        } catch (_: Throwable) {
            true
        }
    }

    private fun requestIgnoreBatteryOptimizations(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return true
        val direct = Intent(
            Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
            Uri.parse("package:${appContext.packageName}"),
        )
        if (startSettingsActivity(direct)) return true
        // 部分国产 ROM 屏蔽了直达弹框：退到电池优化总列表让用户自己找
        return startSettingsActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
    }

    private fun startSettingsActivity(intent: Intent): Boolean {
        return try {
            launchActivity(intent)
            true
        } catch (_: Throwable) {
            false
        }
    }

    /** 有 Activity 用 Activity 拉起（与搬家前一致，返回栈落在本 App 任务上），否则用 application context。 */
    private fun launchActivity(intent: Intent) {
        val activity = activityRef?.get()
        if (activity != null) {
            activity.startActivity(intent)
        } else {
            appContext.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        }
    }

    // ── 以下为原 MainActivity 的实现，搬入引擎级宿主，逻辑未改 ──────────

    private fun connectivityManager(): ConnectivityManager? {
        return appContext.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
    }

    private fun readNetworkSnapshot(): Pair<Boolean, String> {
        val cm = connectivityManager() ?: return true to "unknown"
        return try {
            val active = cm.activeNetwork ?: return false to "none"
            val caps = cm.getNetworkCapabilities(active) ?: return false to "none"
            // 仅要求具备 INTERNET 能力而非 VALIDATED，避免纯局域网无公网环境被误判离线
            val online = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            if (!online) return false to "none"
            val transport = when {
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) -> "vpn"
                else -> "other"
            }
            true to transport
        } catch (_: Throwable) {
            true to "unknown"
        }
    }

    private fun emitNetworkStateIfChanged(force: Boolean = false) {
        mainHandler.post {
            val (online, transport) = readNetworkSnapshot()
            val prevOnline = lastReportedOnline
            val prevTransport = lastReportedTransport
            val switched = prevOnline == true && online && prevTransport != null && prevTransport != transport
            if (!force && prevOnline == online && !switched) {
                return@post
            }
            lastReportedOnline = online
            lastReportedTransport = transport
            eventSink?.success(
                mapOf(
                    "type" to "network",
                    "online" to online,
                    "switched" to switched,
                    "transport" to transport,
                )
            )
        }
    }

    private fun startNetworkMonitor() {
        stopNetworkMonitor()
        lastReportedOnline = null
        lastReportedTransport = null
        emitNetworkStateIfChanged(force = true)

        val cm = connectivityManager() ?: return
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                emitNetworkStateIfChanged()
            }

            override fun onCapabilitiesChanged(
                network: Network,
                networkCapabilities: NetworkCapabilities,
            ) {
                emitNetworkStateIfChanged()
            }

            override fun onLost(network: Network) {
                // onLost 回调触发瞬间 activeNetwork 可能尚未切换完成，稍作同步重检
                mainHandler.postDelayed({ emitNetworkStateIfChanged() }, 150L)
            }
        }
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                cm.registerDefaultNetworkCallback(cb)
            } else {
                val request = NetworkRequest.Builder()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .build()
                cm.registerNetworkCallback(request, cb)
            }
            networkCallback = cb
        } catch (_: Throwable) {
            networkCallback = null
        }
    }

    private fun stopNetworkMonitor() {
        val cb = networkCallback ?: return
        networkCallback = null
        try {
            connectivityManager()?.unregisterNetworkCallback(cb)
        } catch (_: Throwable) {
        }
    }

    private fun openExternalUrl(rawUrl: String?): Boolean {
        if (rawUrl.isNullOrBlank()) return false
        return try {
            val uri = Uri.parse(rawUrl)
            val scheme = uri.scheme?.lowercase()
            if (scheme != "http" && scheme != "https" && scheme != "mailto") {
                return false
            }
            val intent = Intent(Intent.ACTION_VIEW, uri).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            launchActivity(intent)
            true
        } catch (_: Throwable) {
            false
        }
    }

    private fun updatesDirectory(): File {
        val dir = File(appContext.cacheDir, "updates")
        if (!dir.exists()) {
            dir.mkdirs()
        }
        return dir
    }

    @Suppress("DEPRECATION")
    private fun readAppInfo(): Map<String, Any> {
        val packageManager = appContext.packageManager
        val packageName = appContext.packageName
        val pkgInfo = try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                packageManager.getPackageInfo(
                    packageName,
                    PackageManager.PackageInfoFlags.of(0L),
                )
            } else {
                packageManager.getPackageInfo(packageName, 0)
            }
        } catch (_: Throwable) {
            null
        }
        val versionName = pkgInfo?.versionName?.takeIf { it.isNotBlank() } ?: "1.0.0"
        val versionCode = if (pkgInfo == null) {
            1L
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            pkgInfo.longVersionCode
        } else {
            pkgInfo.versionCode.toLong()
        }
        val abis = Build.SUPPORTED_ABIS?.filter { it.isNotBlank() } ?: emptyList()
        return mapOf(
            "platform" to "android",
            "versionName" to versionName,
            "versionCode" to versionCode.toInt(),
            "packageName" to packageName,
            "supportedAbis" to abis,
            "updatesDir" to updatesDirectory().absolutePath,
            "canInstallApk" to true,
        )
    }

    private fun computeSha256File(path: String): String? {
        val file = File(path)
        if (!file.isFile) return null
        return try {
            val md = MessageDigest.getInstance("SHA-256")
            val buf = ByteArray(64 * 1024)
            FileInputStream(file).use { fis ->
                while (true) {
                    val n = fis.read(buf)
                    if (n <= 0) break
                    md.update(buf, 0, n)
                }
            }
            val digest = md.digest()
            val sb = StringBuilder(digest.size * 2)
            for (b in digest) {
                sb.append(String.format("%02x", b.toInt() and 0xff))
            }
            sb.toString()
        } catch (_: Throwable) {
            null
        }
    }

    private fun canInstallPackages(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            try {
                appContext.packageManager.canRequestPackageInstalls()
            } catch (_: Throwable) {
                false
            }
        } else {
            true
        }
    }

    private fun openInstallPermissionSettings(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return true
        return try {
            val intent = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${appContext.packageName}"),
            ).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            launchActivity(intent)
            true
        } catch (_: Throwable) {
            try {
                val fallback = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES).apply {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                launchActivity(fallback)
                true
            } catch (_: Throwable) {
                false
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun prepareApkInstall(path: String): Pair<Map<String, Any>, File?> {
        val packageManager = appContext.packageManager
        val packageName = appContext.packageName
        return try {
            val updatesRoot = updatesDirectory().canonicalFile
            val apkFile = File(path).canonicalFile
            val rootPrefix = updatesRoot.path.trimEnd(File.separatorChar) + File.separatorChar
            if (!apkFile.path.startsWith(rootPrefix)) {
                return mapOf(
                    "status" to "invalidPath",
                    "message" to "APK must be inside updates directory",
                ) to null
            }
            if (!apkFile.isFile || apkFile.length() <= 0L || !apkFile.name.endsWith(".apk", ignoreCase = true)) {
                return mapOf(
                    "status" to "missing",
                    "message" to "APK file missing or empty",
                ) to null
            }
            val archiveInfo = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                packageManager.getPackageArchiveInfo(
                    apkFile.absolutePath,
                    PackageManager.PackageInfoFlags.of(0L),
                )
            } else {
                packageManager.getPackageArchiveInfo(apkFile.absolutePath, 0)
            }
            if (archiveInfo == null) {
                return mapOf(
                    "status" to "invalidApk",
                    "message" to "Failed to parse APK package archive",
                ) to null
            }
            if (archiveInfo.packageName != packageName) {
                return mapOf(
                    "status" to "packageMismatch",
                    "message" to "APK package ${archiveInfo.packageName} does not match $packageName",
                ) to null
            }
            if (!canInstallPackages()) {
                return mapOf(
                    "status" to "needsPermission",
                    "message" to "Install unknown apps permission required",
                ) to null
            }
            mapOf("status" to "ready") to apkFile
        } catch (t: Throwable) {
            mapOf(
                "status" to "launchFailed",
                "message" to (t.message ?: t.javaClass.simpleName),
            ) to null
        }
    }

    private fun launchApkInstaller(apkFile: File): Map<String, Any> {
        return try {
            val authority = "${appContext.packageName}.update_fileprovider"
            val contentUri = FileProvider.getUriForFile(appContext, authority, apkFile)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(contentUri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            launchActivity(intent)
            mapOf("status" to "launched")
        } catch (t: Throwable) {
            mapOf(
                "status" to "launchFailed",
                "message" to (t.message ?: t.javaClass.simpleName),
            )
        }
    }

    private fun compressImageIfNeeded(
        inputPath: String,
        outputPath: String,
        maxLongEdge: Int,
        quality: Int,
    ): Boolean {
        val inFile = File(inputPath)
        val outFile = File(outputPath)
        if (!inFile.isFile) return false
        val origSize = inFile.length()
        if (origSize <= 0L) return false

        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(inputPath, bounds)
        val rawW = bounds.outWidth
        val rawH = bounds.outHeight
        if (rawW <= 0 || rawH <= 0) return false

        val orientation = try {
            ExifInterface(inputPath).getAttributeInt(
                ExifInterface.TAG_ORIENTATION,
                ExifInterface.ORIENTATION_NORMAL,
            )
        } catch (_: Throwable) {
            ExifInterface.ORIENTATION_NORMAL
        }
        val rotated90 = orientation == ExifInterface.ORIENTATION_ROTATE_90 ||
            orientation == ExifInterface.ORIENTATION_ROTATE_270 ||
            orientation == ExifInterface.ORIENTATION_TRANSPOSE ||
            orientation == ExifInterface.ORIENTATION_TRANSVERSE
        val effW = if (rotated90) rawH else rawW
        val effH = if (rotated90) rawW else rawH
        val longEdge = max(effW, effH)

        if (longEdge <= maxLongEdge && origSize <= COMPRESS_SIZE_THRESHOLD) {
            return false
        }

        var sampleSize = 1
        while (longEdge / (sampleSize * 2) >= maxLongEdge) {
            sampleSize *= 2
        }

        val decodeOpts = BitmapFactory.Options().apply {
            inSampleSize = sampleSize
            inPreferredConfig = Bitmap.Config.ARGB_8888
        }
        var decoded: Bitmap? = null
        var oriented: Bitmap? = null
        var flattened: Bitmap? = null
        return try {
            decoded = BitmapFactory.decodeFile(inputPath, decodeOpts) ?: return false
            oriented = applyExifOrientation(decoded, orientation)
            if (oriented !== decoded) {
                decoded.recycle()
                decoded = null
            }
            val src = oriented!!
            val srcMax = max(src.width, src.height)
            val targetW: Int
            val targetH: Int
            if (srcMax > maxLongEdge) {
                val scale = maxLongEdge.toFloat() / srcMax.toFloat()
                targetW = max(1, (src.width * scale).roundToInt())
                targetH = max(1, (src.height * scale).roundToInt())
            } else {
                targetW = src.width
                targetH = src.height
            }

            // JPEG 无透明通道：PNG/WebP 透明区垫白，避免变成纯黑
            flattened = Bitmap.createBitmap(targetW, targetH, Bitmap.Config.ARGB_8888)
            val canvas = Canvas(flattened)
            canvas.drawColor(Color.WHITE)
            val matrix = Matrix().apply {
                setScale(targetW.toFloat() / src.width.toFloat(), targetH.toFloat() / src.height.toFloat())
            }
            canvas.drawBitmap(src, matrix, null)

            outFile.parentFile?.mkdirs()
            FileOutputStream(outFile).use { fos ->
                if (!flattened.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(50, 95), fos)) {
                    return false
                }
            }

            if (outFile.length() <= 0L || outFile.length() >= origSize) {
                outFile.delete()
                false
            } else {
                true
            }
        } catch (_: Throwable) {
            outFile.delete()
            false
        } finally {
            flattened?.recycle()
            oriented?.recycle()
            decoded?.recycle()
        }
    }

    private fun applyExifOrientation(bitmap: Bitmap, orientation: Int): Bitmap {
        val m = Matrix()
        when (orientation) {
            ExifInterface.ORIENTATION_ROTATE_90 -> m.postRotate(90f)
            ExifInterface.ORIENTATION_ROTATE_180 -> m.postRotate(180f)
            ExifInterface.ORIENTATION_ROTATE_270 -> m.postRotate(270f)
            ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> m.preScale(-1f, 1f)
            ExifInterface.ORIENTATION_FLIP_VERTICAL -> m.preScale(1f, -1f)
            ExifInterface.ORIENTATION_TRANSPOSE -> {
                m.postRotate(90f)
                m.preScale(-1f, 1f)
            }
            ExifInterface.ORIENTATION_TRANSVERSE -> {
                m.postRotate(270f)
                m.preScale(-1f, 1f)
            }
            else -> return bitmap
        }
        return Bitmap.createBitmap(bitmap, 0, 0, bitmap.width, bitmap.height, m, true)
    }
}
