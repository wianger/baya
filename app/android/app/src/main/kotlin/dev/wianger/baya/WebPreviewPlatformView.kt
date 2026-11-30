package dev.wianger.baya

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.os.Handler
import android.os.Looper
import android.view.View
import android.webkit.ConsoleMessage
import android.webkit.CookieManager
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import io.flutter.plugin.common.StandardMessageCodec
import io.flutter.plugin.platform.PlatformView
import io.flutter.plugin.platform.PlatformViewFactory
import java.io.ByteArrayOutputStream

/**
 * Native Android WebView PlatformView for Baya's in-app Web Preview:
 * captures console/HTTP errors, supports Mobile/Desktop viewport switching,
 * and captures PNG screenshots that can be sent directly back to the active Agent.
 */
object WebPreviewPlatformView {
    const val VIEW_TYPE = "dev.wianger.baya/web_preview"

    fun register(flutterEngine: FlutterEngine) {
        flutterEngine.platformViewsController.registry.registerViewFactory(
            VIEW_TYPE,
            Factory(flutterEngine.dartExecutor.binaryMessenger)
        )
    }

    private class Factory(private val messenger: BinaryMessenger) :
        PlatformViewFactory(StandardMessageCodec.INSTANCE) {
        override fun create(context: Context, viewId: Int, args: Any?): PlatformView {
            @Suppress("UNCHECKED_CAST")
            val params = args as? Map<String, Any?> ?: emptyMap()
            return PreviewWebView(context, viewId, params, messenger)
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private class PreviewWebView(
        context: Context,
        viewId: Int,
        params: Map<String, Any?>,
        messenger: BinaryMessenger,
    ) : PlatformView, MethodChannel.MethodCallHandler {
        private val main = Handler(Looper.getMainLooper())
        private val channel = MethodChannel(messenger, "${VIEW_TYPE}_$viewId")
        private val webView = WebView(context)
        private val defaultUa: String

        init {
            channel.setMethodCallHandler(this)
            val settings = webView.settings
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.useWideViewPort = true
            settings.loadWithOverviewMode = true
            settings.builtInZoomControls = true
            settings.displayZoomControls = false
            settings.mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
            defaultUa = settings.userAgentString

            val cookies = CookieManager.getInstance()
            cookies.setAcceptCookie(true)
            cookies.setAcceptThirdPartyCookies(webView, true)

            webView.webChromeClient = object : WebChromeClient() {
                override fun onConsoleMessage(msg: ConsoleMessage): Boolean {
                    val level = when (msg.messageLevel()) {
                        ConsoleMessage.MessageLevel.ERROR -> "error"
                        ConsoleMessage.MessageLevel.WARNING -> "warn"
                        else -> null
                    }
                    if (level != null) {
                        emitEvent(
                            "console",
                            mapOf(
                                "level" to level,
                                "message" to (msg.message() ?: ""),
                                "source" to (msg.sourceId() ?: ""),
                                "line" to msg.lineNumber(),
                            )
                        )
                    }
                    return super.onConsoleMessage(msg)
                }

                override fun onReceivedTitle(view: WebView?, title: String?) {
                    if (!title.isNullOrBlank()) {
                        emitEvent("title", mapOf("title" to title))
                    }
                }
            }

            webView.webViewClient = object : WebViewClient() {
                override fun onPageFinished(view: WebView?, url: String?) {
                    emitEvent(
                        "pageFinished",
                        mapOf(
                            "url" to (url ?: ""),
                            "canGoBack" to (view?.canGoBack() == true),
                            "canGoForward" to (view?.canGoForward() == true),
                        )
                    )
                }

                override fun onReceivedError(
                    view: WebView?,
                    request: WebResourceRequest?,
                    error: WebResourceError?,
                ) {
                    if (request?.isForMainFrame == true) {
                        emitEvent(
                            "console",
                            mapOf(
                                "level" to "error",
                                "message" to "Load failed: ${error?.description ?: "unknown"} (${request.url})",
                                "source" to request.url.toString(),
                                "line" to 0,
                            )
                        )
                    }
                }

                override fun onReceivedHttpError(
                    view: WebView?,
                    request: WebResourceRequest?,
                    errorResponse: WebResourceResponse?,
                ) {
                    val code = errorResponse?.statusCode ?: return
                    if (code >= 400) {
                        emitEvent(
                            "console",
                            mapOf(
                                "level" to "error",
                                "message" to "HTTP $code ${errorResponse.reasonPhrase ?: ""} (${request?.url ?: ""})".trim(),
                                "source" to (request?.url?.toString() ?: ""),
                                "line" to 0,
                            )
                        )
                    }
                }
            }

            val initialUrl = params["url"] as? String
            if (!initialUrl.isNullOrBlank()) {
                webView.loadUrl(initialUrl)
            }
        }

        private fun emitEvent(method: String, payload: Map<String, Any?>) {
            main.post { channel.invokeMethod(method, payload) }
        }

        override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
            when (call.method) {
                "loadUrl" -> {
                    val url = call.argument<String>("url")
                    if (!url.isNullOrBlank()) webView.loadUrl(url)
                    result.success(null)
                }
                "reload" -> {
                    webView.reload()
                    result.success(null)
                }
                "goBack" -> {
                    if (webView.canGoBack()) webView.goBack()
                    result.success(null)
                }
                "goForward" -> {
                    if (webView.canGoForward()) webView.goForward()
                    result.success(null)
                }
                "setDesktopMode" -> {
                    val desktop = call.argument<Boolean>("desktop") == true
                    val settings = webView.settings
                    settings.userAgentString = if (desktop) {
                        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
                    } else {
                        defaultUa
                    }
                    settings.useWideViewPort = true
                    settings.loadWithOverviewMode = desktop
                    webView.reload()
                    result.success(null)
                }
                "captureScreenshot" -> {
                    val width = webView.width
                    val height = webView.height
                    if (width <= 0 || height <= 0) {
                        result.error("empty", "WebView has not rendered yet.", null)
                        return
                    }
                    try {
                        val scale = if (width > 1080) 1080f / width else 1f
                        val bmpW = (width * scale).toInt().coerceAtLeast(1)
                        val bmpH = (height * scale).toInt().coerceAtLeast(1)
                        val bitmap = Bitmap.createBitmap(bmpW, bmpH, Bitmap.Config.ARGB_8888)
                        val canvas = Canvas(bitmap)
                        canvas.scale(scale, scale)
                        webView.draw(canvas)
                        val out = ByteArrayOutputStream()
                        bitmap.compress(Bitmap.CompressFormat.PNG, 90, out)
                        bitmap.recycle()
                        result.success(out.toByteArray())
                    } catch (error: Exception) {
                        result.error("screenshot", error.message ?: "$error", null)
                    }
                }
                else -> result.notImplemented()
            }
        }

        override fun getView(): View = webView

        override fun dispose() {
            channel.setMethodCallHandler(null)
            webView.stopLoading()
            webView.destroy()
        }
    }
}
