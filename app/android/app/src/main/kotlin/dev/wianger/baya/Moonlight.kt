package dev.wianger.baya

import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.GLES20
import com.limelight.binding.video.MediaCodecHelper
import android.app.Activity
import android.content.Context
import android.graphics.Rect
import android.net.ConnectivityManager
import android.os.Handler
import android.os.Looper
import android.util.Base64
import android.view.Surface
import android.view.SurfaceHolder
import com.limelight.binding.audio.AndroidAudioRenderer
import com.limelight.nvstream.av.audio.AudioRenderer
import com.limelight.binding.crypto.AndroidCryptoProvider
import com.limelight.binding.video.CrashListener
import com.limelight.binding.video.MediaCodecDecoderRenderer
import com.limelight.binding.video.PerfOverlayListener
import com.limelight.nvstream.NvConnection
import com.limelight.nvstream.NvConnectionListener
import com.limelight.nvstream.StreamConfiguration
import com.limelight.nvstream.http.ComputerDetails
import com.limelight.nvstream.http.NvApp
import com.limelight.nvstream.http.NvHTTP
import com.limelight.nvstream.http.PairingManager
import com.limelight.nvstream.input.KeyboardPacket
import com.limelight.nvstream.jni.MoonBridge
import com.limelight.preferences.PreferenceConfiguration
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.EventChannel
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import io.flutter.view.TextureRegistry
import java.io.ByteArrayInputStream
import java.security.SecureRandom
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.util.concurrent.Executors

/**
 * A computer's screen through Moonlight's streaming core: pairing with
 * Sunshine, a stream decoded by MediaCodec in low-latency mode straight
 * into a Flutter texture, and the mouse and keyboard back.
 */
object Moonlight {
    private const val HTTP_PORT = 47989
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())

    private var activity: Activity? = null
    private var textures: TextureRegistry? = null
    private var methodChannel: MethodChannel? = null
    private var eventChannel: EventChannel? = null
    private var events: EventChannel.EventSink? = null

    @Volatile
    private var sessionToken: Long = 0L
    private var connection: NvConnection? = null
    private var producer: TextureRegistry.SurfaceProducer? = null
    private var decoder: MediaCodecDecoderRenderer? = null
    private var audioRenderer: MutableAudioRenderer? = null
    private var activePrefs: PreferenceConfiguration? = null

    fun attach(activity: Activity, engine: FlutterEngine) {
        this.activity = activity
        textures = engine.renderer
        val messenger = engine.dartExecutor.binaryMessenger
        methodChannel = MethodChannel(messenger, "dev.wianger.baya/moonlight").also {
            it.setMethodCallHandler(::handle)
        }
        eventChannel = EventChannel(messenger, "dev.wianger.baya/moonlight/events").also {
            it.setStreamHandler(
                object : EventChannel.StreamHandler {
                    override fun onListen(arguments: Any?, sink: EventChannel.EventSink) {
                        events = sink
                    }

                    override fun onCancel(arguments: Any?) {
                        events = null
                    }
                },
            )
        }
    }

    fun detach(leaving: Activity) {
        if (activity !== leaving) return
        stop()
        methodChannel?.setMethodCallHandler(null)
        methodChannel = null
        eventChannel?.setStreamHandler(null)
        eventChannel = null
        events = null
        textures = null
        activity = null
    }

    private fun emit(event: Map<String, Any?>) {
        main.post { events?.success(event) }
    }

    /** This phone to Sunshine: one random id per install, as Moonlight keeps it. */
    private fun uniqueId(context: Context): String {
        val prefs = context.getSharedPreferences("moonlight", Context.MODE_PRIVATE)
        prefs.getString("unique_id", null)?.let { return it }
        val bytes = ByteArray(8).also { SecureRandom().nextBytes(it) }
        val id = bytes.joinToString("") { "%02x".format(it) }
        prefs.edit().putString("unique_id", id).apply()
        return id
    }

    private fun requireActivity(): Activity =
        activity ?: throw IllegalStateException("Moonlight is not attached to an Activity.")

    private fun crypto(context: Context) = AndroidCryptoProvider(context.applicationContext)

    private fun certificate(base64: String?): X509Certificate? = base64?.let {
        CertificateFactory.getInstance("X.509")
            .generateCertificate(ByteArrayInputStream(Base64.decode(it, Base64.NO_WRAP))) as X509Certificate
    }

    private fun http(context: Context, address: String, cert: X509Certificate?) = NvHTTP(
        ComputerDetails.AddressTuple(address, HTTP_PORT),
        0,
        uniqueId(context),
        cert,
        crypto(context),
    )

    private fun handle(call: MethodCall, result: MethodChannel.Result) {
        fun background(work: () -> Any?) = worker.execute {
            try {
                val value = work()
                main.post { result.success(value) }
            } catch (error: Exception) {
                main.post { result.error("moonlight", error.message ?: error.toString(), null) }
            }
        }
        val connection = connection
        when (call.method) {
            // Pairs with [pin], which the computer's Baya hands to Sunshine.
            "pair" -> background {
                val context = requireActivity().applicationContext
                val address = call.argument<String>("address")!!
                val pin = call.argument<String>("pin")!!
                val http = http(context, address, null)
                val pairing = http.pairingManager
                val state = pairing.pair(http.getServerInfo(true), pin)
                mapOf(
                    "state" to state.name,
                    "cert" to pairing.pairedCert?.let { Base64.encodeToString(it.encoded, Base64.NO_WRAP) },
                )
            }
            "paired" -> background {
                val context = requireActivity().applicationContext
                val http = http(context, call.argument<String>("address")!!, certificate(call.argument("cert")))
                http.getPairState() == PairingManager.PairState.PAIRED
            }
            "start" -> start(call, result)
            "stop" -> {
                stop()
                result.success(null)
            }
            "mouseMove" -> {
                connection?.sendMouseMove(
                    (call.argument<Int>("dx") ?: 0).toShort(),
                    (call.argument<Int>("dy") ?: 0).toShort(),
                )
                result.success(null)
            }
            "mousePosition" -> {
                connection?.sendMousePosition(
                    (call.argument<Int>("x") ?: 0).toShort(),
                    (call.argument<Int>("y") ?: 0).toShort(),
                    (call.argument<Int>("width") ?: 1).toShort(),
                    (call.argument<Int>("height") ?: 1).toShort(),
                )
                result.success(null)
            }
            "button" -> {
                val button = (call.argument<Int>("button") ?: 1).toByte()
                if (call.argument<Boolean>("down") == true) {
                    connection?.sendMouseButtonDown(button)
                } else {
                    connection?.sendMouseButtonUp(button)
                }
                result.success(null)
            }
            "scroll" -> {
                val amount = (call.argument<Int>("amount") ?: 0).toShort()
                if (call.argument<Boolean>("horizontal") == true) {
                    connection?.sendMouseHighResHScroll(amount)
                } else {
                    connection?.sendMouseHighResScroll(amount)
                }
                result.success(null)
            }
            "key" -> {
                connection?.sendKeyboardInput(
                    (call.argument<Int>("code") ?: 0).toShort(),
                    if (call.argument<Boolean>("down") == true) KeyboardPacket.KEY_DOWN else KeyboardPacket.KEY_UP,
                    (call.argument<Int>("modifiers") ?: 0).toByte(),
                    0,
                )
                result.success(null)
            }
            "text" -> {
                connection?.sendUtf8Text(call.argument<String>("text") ?: "")
                result.success(null)
            }
            "perfOverlay" -> {
                activePrefs?.enablePerfOverlay = call.argument<Boolean>("enabled") == true
                result.success(null)
            }
            "setMuted" -> {
                audioRenderer?.muted = call.argument<Boolean>("muted") == true
                result.success(null)
            }
            else -> result.notImplemented()
        }
    }

    private fun start(call: MethodCall, result: MethodChannel.Result) {
        stop()
        val hostActivity = activity
        val textureRegistry = textures
        if (hostActivity == null || textureRegistry == null) {
            result.error("moonlight", "Activity is not attached.", null)
            return
        }
        val token = ++sessionToken
        val appContext = hostActivity.applicationContext
        val address = call.argument<String>("address")!!
        val cert = certificate(call.argument("cert"))
        val startMuted = call.argument<Boolean>("muted") == true
        val prefs = PreferenceConfiguration().apply {
            width = call.argument<Int>("width") ?: 1920
            height = call.argument<Int>("height") ?: 1080
            fps = call.argument<Int>("fps") ?: 60
            bitrate = call.argument<Int>("bitrate") ?: 20000
            videoFormat = NativeHelpers.parseCodec(call.argument<String>("codec"))
            enablePerfOverlay = call.argument<Boolean>("perfOverlay") == true
        }
        activePrefs = prefs
        // Moonlight picks decoder workarounds by GPU (Adreno, PowerVR...).
        MediaCodecHelper.initialize(appContext, glRenderer())
        val texture = textureRegistry.createSurfaceProducer()
        texture.setSize(prefs.width, prefs.height)
        producer = texture
        val listener = Listener()
        val decoder = MediaCodecDecoderRenderer(
            hostActivity,
            prefs,
            CrashListener { emit(mapOf("event" to "decoderCrashed", "message" to it.message)) },
            0,
            (hostActivity.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager).isActiveNetworkMetered,
            false,
            "",
            PerfOverlayListener { text -> emit(mapOf("event" to "stats", "text" to text)) },
        )
        decoder.setRenderTarget(TextureHolder(texture))
        this.decoder = decoder
        worker.execute {
            try {
                if (token != sessionToken) {
                    main.post { result.error("cancelled", "Stream stopped before starting.", null) }
                    return@execute
                }
                val http = http(appContext, address, cert)
                val details = http.getComputerDetails(true)
                // Sunshine's own desktop, else whatever it lists first.
                val apps = http.appList
                val app = apps.firstOrNull { it.appName.equals("Desktop", ignoreCase = true) }
                    ?: apps.firstOrNull()
                    ?: NvApp("Desktop")
                val formats = NativeHelpers.supportedVideoFormats(
                    prefs.videoFormat,
                    decoder.isHevcSupported,
                    decoder.isAv1Supported,
                )
                val config = StreamConfiguration.Builder()
                    .setResolution(prefs.width, prefs.height)
                    .setLaunchRefreshRate(prefs.fps)
                    .setRefreshRate(prefs.fps)
                    .setApp(app)
                    .setBitrate(prefs.bitrate)
                    .setEnableSops(false)
                    .enableLocalAudioPlayback(false)
                    // Tailscale's tunnel carries 1280-byte packets.
                    .setMaxPacketSize(1024)
                    .setRemoteConfiguration(StreamConfiguration.STREAM_CFG_AUTO)
                    .setSupportedVideoFormats(formats)
                    .setClientRefreshRateX100(prefs.fps * 100)
                    .setColorSpace(decoder.preferredColorSpace)
                    .setColorRange(decoder.preferredColorRange)
                    .build()
                val conn = NvConnection(
                    appContext,
                    ComputerDetails.AddressTuple(address, HTTP_PORT),
                    details.httpsPort,
                    uniqueId(appContext),
                    config,
                    crypto(appContext),
                    cert,
                )
                main.post {
                    val activeActivity = activity
                    if (token != sessionToken || activeActivity == null || producer !== texture) {
                        result.error("cancelled", "Stream stopped before starting.", null)
                        return@post
                    }
                    connection = conn
                    val audio = MutableAudioRenderer(
                        AndroidAudioRenderer(activeActivity, false),
                        startMuted,
                    )
                    audioRenderer = audio
                    result.success(mapOf("texture" to texture.id()))
                    conn.start(audio, decoder, listener)
                }
            } catch (error: Exception) {
                main.post {
                    if (token == sessionToken) stop()
                    result.error("moonlight", error.message ?: error.toString(), null)
                }
            }
        }
    }

    fun stop() {
        sessionToken++
        decoder?.prepareForStop()
        connection?.stop()
        connection = null
        decoder = null
        audioRenderer = null
        activePrefs = null
        producer?.release()
        producer = null
    }

    /** Wraps [AndroidAudioRenderer] so the user can mute/unmute stream audio live. */
    private class MutableAudioRenderer(
        private val delegate: AndroidAudioRenderer,
        initialMuted: Boolean,
    ) : AudioRenderer {
        @Volatile
        var muted: Boolean = initialMuted

        override fun setup(
            audioConfiguration: MoonBridge.AudioConfiguration,
            sampleRate: Int,
            samplesPerFrame: Int,
        ): Int = delegate.setup(audioConfiguration, sampleRate, samplesPerFrame)

        override fun start() = delegate.start()

        override fun playDecodedAudio(audioData: ShortArray) {
            if (!muted) {
                delegate.playDecodedAudio(audioData)
            }
        }

        override fun stop() = delegate.stop()

        override fun cleanup() = delegate.cleanup()
    }

    private class Listener : NvConnectionListener {
        override fun stageStarting(stage: String) = emit(mapOf("event" to "stage", "stage" to stage))
        override fun stageComplete(stage: String) = Unit
        override fun stageFailed(stage: String, portFlags: Int, errorCode: Int) = emit(
            mapOf(
                "event" to "failed",
                "stage" to stage,
                "code" to errorCode,
                "ports" to MoonBridge.stringifyPortFlags(portFlags, ", "),
            ),
        )
        override fun connectionStarted() = emit(mapOf("event" to "started"))
        override fun connectionTerminated(errorCode: Int) =
            emit(mapOf("event" to "ended", "code" to errorCode))
        override fun connectionStatusUpdate(connectionStatus: Int) = emit(
            mapOf(
                "event" to "status",
                "poor" to (connectionStatus == MoonBridge.CONN_STATUS_POOR),
            ),
        )
        override fun displayMessage(message: String) = emit(mapOf("event" to "message", "text" to message))
        override fun displayTransientMessage(message: String) =
            emit(mapOf("event" to "message", "text" to message))
        override fun rumble(controllerNumber: Short, lowFreqMotor: Short, highFreqMotor: Short) = Unit
        override fun rumbleTriggers(controllerNumber: Short, leftTrigger: Short, rightTrigger: Short) = Unit
        override fun setHdrMode(enabled: Boolean, hdrMetadata: ByteArray?) = Unit
        override fun setMotionEventState(controllerNumber: Short, motionType: Byte, reportRateHz: Short) = Unit
        override fun setControllerLED(controllerNumber: Short, r: Byte, g: Byte, b: Byte) = Unit
    }

    /** The decoder draws into a Flutter texture; it only asks for the surface. */
    private class TextureHolder(private val texture: TextureRegistry.SurfaceProducer) : SurfaceHolder {
        override fun getSurface(): Surface = texture.surface
        override fun addCallback(callback: SurfaceHolder.Callback?) = Unit
        override fun removeCallback(callback: SurfaceHolder.Callback?) = Unit
        override fun isCreating() = false
        @Deprecated("Deprecated in Java")
        override fun setType(type: Int) = Unit
        override fun setFixedSize(width: Int, height: Int) = Unit
        override fun setSizeFromLayout() = Unit
        override fun setFormat(format: Int) = Unit
        override fun setKeepScreenOn(screenOn: Boolean) = Unit
        override fun lockCanvas() = null
        override fun lockCanvas(dirty: Rect?) = null
        override fun unlockCanvasAndPost(canvas: android.graphics.Canvas?) = Unit
        override fun getSurfaceFrame() = Rect()
    }

    /** The GPU's GL_RENDERER string, from a throwaway offscreen context. */
    private fun glRenderer(): String = runCatching {
        val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        val version = IntArray(2)
        EGL14.eglInitialize(display, version, 0, version, 1)
        val configs = arrayOfNulls<EGLConfig>(1)
        val count = IntArray(1)
        EGL14.eglChooseConfig(
            display,
            intArrayOf(EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT, EGL14.EGL_NONE),
            0, configs, 0, 1, count, 0,
        )
        val context = EGL14.eglCreateContext(
            display, configs[0], EGL14.EGL_NO_CONTEXT,
            intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE), 0,
        )
        val surface = EGL14.eglCreatePbufferSurface(
            display, configs[0], intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE), 0,
        )
        EGL14.eglMakeCurrent(display, surface, surface, context)
        val renderer = GLES20.glGetString(GLES20.GL_RENDERER) ?: ""
        EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
        EGL14.eglDestroySurface(display, surface)
        EGL14.eglDestroyContext(display, context)
        renderer
    }.getOrDefault("")
}
