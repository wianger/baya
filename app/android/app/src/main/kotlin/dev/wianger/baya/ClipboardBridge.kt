package dev.wianger.baya

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.core.content.FileProvider
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import java.io.ByteArrayOutputStream
import java.io.File

/**
 * Bidirectional PNG image clipboard bridge for Android (`dev.wianger.baya/clipboard`),
 * backing Moonlight remote desktop image clipboard sync alongside plain text.
 */
object ClipboardBridge {
    private const val CHANNEL = "dev.wianger.baya/clipboard"
    private const val MAX_IMAGE_BYTES = 4 * 1024 * 1024

    fun attach(context: Context, messenger: BinaryMessenger) {
        val appContext = context.applicationContext
        MethodChannel(messenger, CHANNEL).setMethodCallHandler { call, result ->
            val manager = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            if (manager == null) {
                result.success(null)
                return@setMethodCallHandler
            }
            when (call.method) {
                "readImage" -> {
                    try {
                        val clip = manager.primaryClip
                        val desc = clip?.description
                        val hasImageMime = desc != null && (0 until desc.mimeTypeCount).any {
                            desc.getMimeType(it).startsWith("image/")
                        }
                        val uri = if (clip != null && clip.itemCount > 0) clip.getItemAt(0).uri else null
                        if (!hasImageMime || uri == null) {
                            result.success(null)
                            return@setMethodCallHandler
                        }
                        val bmp = appContext.contentResolver.openInputStream(uri)?.use { stream ->
                            BitmapFactory.decodeStream(stream)
                        }
                        if (bmp == null) {
                            result.success(null)
                            return@setMethodCallHandler
                        }
                        val out = ByteArrayOutputStream()
                        bmp.compress(Bitmap.CompressFormat.PNG, 95, out)
                        bmp.recycle()
                        val bytes = out.toByteArray()
                        result.success(if (bytes.size <= MAX_IMAGE_BYTES) bytes else null)
                    } catch (_: Exception) {
                        result.success(null)
                    }
                }
                "writeImage" -> {
                    val bytes = call.argument<ByteArray>("bytes")
                    if (bytes == null || bytes.isEmpty() || bytes.size > MAX_IMAGE_BYTES) {
                        result.success(false)
                        return@setMethodCallHandler
                    }
                    try {
                        val dir = File(appContext.cacheDir, "clipboard")
                        dir.mkdirs()
                        val file = File(dir, "baya_clip.png")
                        file.writeBytes(bytes)
                        val uri = FileProvider.getUriForFile(
                            appContext,
                            "${appContext.packageName}.clipboardprovider",
                            file
                        )
                        val clip = ClipData.newUri(appContext.contentResolver, "Baya Image", uri)
                        manager.setPrimaryClip(clip)
                        result.success(true)
                    } catch (_: Exception) {
                        result.success(false)
                    }
                }
                else -> result.notImplemented()
            }
        }
    }
}
