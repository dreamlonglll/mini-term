package com.miniterm.mini_term_mobile

import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Matrix
import android.net.Uri
import android.media.ExifInterface
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.Executors
import kotlin.math.max
import kotlin.math.roundToInt

class MainActivity : FlutterActivity() {
    companion object {
        private const val CHANNEL = "com.miniterm.mini_term_mobile/native"
        private const val COMPRESS_SIZE_THRESHOLD = 2L * 1024L * 1024L
    }

    private val worker = Executors.newSingleThreadExecutor()

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, CHANNEL)
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "openUrl" -> {
                        val url = call.argument<String>("url")
                        result.success(openExternalUrl(url))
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
                                runOnUiThread { result.success(ok) }
                            }
                        }
                    }
                    else -> result.notImplemented()
                }
            }
    }

    override fun onDestroy() {
        worker.shutdown()
        super.onDestroy()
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
            startActivity(intent)
            true
        } catch (_: Throwable) {
            false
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
