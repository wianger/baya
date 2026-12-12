package dev.wianger.collie.moonlight

import android.content.Context
import android.util.Log
import android.view.Surface
import androidx.core.content.edit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import java.io.ByteArrayInputStream
import java.nio.ByteBuffer
import java.security.SecureRandom
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.util.Base64

/** A host's streamer: [id] keys what the phone keeps of it; it listens at [address], [httpPort]. */
data class Streamer(
    val id: String,
    val address: String,
    val httpPort: Int,
)

/** What a stream is asked to be. */
data class StreamSettings(
    val width: Int,
    val height: Int,
    val fps: Int,
    val bitrateKbps: Int,
)

/** How a stream goes, told on the core's threads. */
interface StreamListener {
    /** The stream ended without being closed, and why. */
    fun ended(why: String)

    /** The network cannot keep up, or can again. */
    fun poor(poor: Boolean)
}

/**
 * Streams a host's desktop through Moonlight's core: pairs with the host's
 * Sunshine by PIN, launches its desktop and decodes it into a surface.
 * One stream in the process at a time.
 */
class Moonlight(
    context: Context,
) {
    private val prefs = context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private val uniqueId: String =
        synchronized(Moonlight::class) {
            prefs.getString(UNIQUE_ID, null)
                ?: Pairing.hex(ByteArray(UNIQUE_ID_BYTES).also(SecureRandom()::nextBytes)).also {
                    prefs.edit(commit = true) { putString(UNIQUE_ID, it) }
                }
        }

    private suspend fun transport(streamer: Streamer) =
        withContext(Dispatchers.IO) {
            HttpTransport(streamer.address, streamer.httpPort, KeystoreIdentity.load(), uniqueId, pinned(streamer))
        }

    /** Whether the desktop of [host] is driven by touch rather than as a trackpad, as last chosen. */
    fun prefersTouch(host: String): Boolean = prefs.getBoolean(TOUCH + host, false)

    fun setPrefersTouch(
        host: String,
        touch: Boolean,
    ) = prefs.edit { putBoolean(TOUCH + host, touch) }

    /** Whether the sound of [host]'s desktop is silenced here, as last chosen. */
    fun prefersMuted(host: String): Boolean = prefs.getBoolean(MUTED + host, false)

    fun setPrefersMuted(
        host: String,
        muted: Boolean,
    ) = prefs.edit { putBoolean(MUTED + host, muted) }

    private fun pinned(streamer: Streamer): X509Certificate? =
        prefs.getString(CERT + streamer.id, null)?.let {
            CertificateFactory.getInstance("X.509").generateCertificate(
                ByteArrayInputStream(Base64.getDecoder().decode(it)),
            ) as X509Certificate
        }

    /** Whether the host's streamer and this phone are paired; forgets a pairing the host no longer has. */
    suspend fun paired(streamer: Streamer): Boolean {
        val transport = transport(streamer)
        if (transport.serverCert == null) return false
        val status =
            try {
                transport.get("serverinfo")["PairStatus"]
            } catch (_: Untrusted) {
                null
            }
        if (status == "1") return true
        prefs.edit(commit = true) { remove(CERT + streamer.id) }
        return false
    }

    /**
     * Pairs with the host's streamer by [pin], which the host must be given
     * meanwhile; returns once both sides keep the pairing.
     */
    suspend fun pair(
        streamer: Streamer,
        pin: String,
    ) {
        val transport = transport(streamer)
        transport.serverCert = null
        val cert = Pairing(transport, KeystoreIdentity.load()).pair(pin)
        prefs.edit(commit = true) { putString(CERT + streamer.id, Base64.getEncoder().encodeToString(cert.encoded)) }
    }

    /**
     * Launches the host's desktop at [settings], for [Connection.start] to
     * stream; [Connection.stop] must follow. Waits for a stream before it
     * to stop: one at a time.
     */
    suspend fun prepare(
        streamer: Streamer,
        settings: StreamSettings,
    ): Connection {
        streaming.lock()
        try {
            val transport = transport(streamer)
            val info = transport.get("serverinfo")
            if (info["PairStatus"] != "1") throw MoonlightException("the host's streamer is not paired with this phone")
            val desktop =
                transport.get("applist").apps.firstOrNull { it.title == DESKTOP }
                    ?: throw MoonlightException("the host's streamer has no app named $DESKTOP")
            val formats = Decoders.formats(settings.width, settings.height, settings.fps)
            if (formats == 0) {
                throw MoonlightException(
                    "this phone cannot decode ${settings.width}x${settings.height} at ${settings.fps} fps",
                )
            }
            // Whatever ran before, from this phone or another, makes way.
            if (info["currentgame"] != "0") transport.get("cancel", waitForPerson = true)

            val inputKey = ByteArray(INPUT_KEY).also(SecureRandom()::nextBytes)
            val inputKeyId = SecureRandom().nextInt()
            val launched =
                transport.get(
                    "launch",
                    listOf(
                        "appid" to desktop.id.toString(),
                        "mode" to "${settings.width}x${settings.height}x${settings.fps}",
                        "additionalStates" to "1",
                        "sops" to "0",
                        "rikey" to Pairing.hex(inputKey),
                        "rikeyid" to inputKeyId.toString(),
                        // The host is the user's own screen: it keeps its sound.
                        "localAudioPlayMode" to "1",
                        "surroundAudioInfo" to STEREO.toString(),
                        "remoteControllersBitmap" to "0",
                        "gcmap" to "0",
                        "gcpersist" to "0",
                    ) + query(Native.launchQuery()),
                    waitForPerson = true,
                )
            if (launched["gamesession"].let { it == null || it == "0" }) {
                throw MoonlightException("the host's streamer did not launch its desktop")
            }
            return Connection(
                transport,
                Launch(
                    address = streamer.address,
                    appVersion = info.require("appversion"),
                    gfeVersion = info["GfeVersion"],
                    rtspUrl = launched["sessionUrl0"],
                    codecModes = info["ServerCodecModeSupport"]?.toIntOrNull() ?: 0,
                    settings = settings,
                    formats = formats,
                    inputKey = inputKey,
                    inputIv = ByteBuffer.allocate(INPUT_KEY).putInt(inputKeyId).array(),
                ),
            )
        } catch (e: Throwable) {
            streaming.unlock()
            throw e
        }
    }

    /** What the core is started with, as the launch made it. */
    internal class Launch(
        val address: String,
        val appVersion: String,
        val gfeVersion: String?,
        val rtspUrl: String?,
        val codecModes: Int,
        val settings: StreamSettings,
        val formats: Int,
        val inputKey: ByteArray,
        val inputIv: ByteArray,
    )

    /**
     * A desktop launched for this phone: [start] streams it, [stop] ends
     * the stream from any thread at any time, [quit] ends the desktop.
     */
    class Connection internal constructor(
        private val transport: Transport,
        private val launch: Launch,
    ) {
        private val lock = Any()
        private var stopped = false
        private var starting: Deferred<Int>? = null
        private var video: Video? = null
        private var audio: Audio? = null

        @Volatile
        private var failure: String? = null

        @Volatile
        private var up = false

        /**
         * Whether the host's sound is silenced here; set before [start],
         * it holds from the first sample.
         */
        var muted = false
            set(value) {
                synchronized(lock) {
                    field = value
                    audio?.mute(value)
                }
            }

        /** Whether the host's streamer takes touches; known once the stream is up. */
        @Volatile
        var takesTouch = false
            private set

        /**
         * Streams into [surface], which must outlive [stop]: returns once
         * pictures flow. Cancelled or stopped meanwhile, it throws. Whatever
         * it comes to, [stop] follows.
         */
        suspend fun start(
            surface: Surface,
            listener: StreamListener,
        ) {
            val result = CompletableDeferred<Int>()
            synchronized(lock) {
                if (stopped) throw CancellationException("the stream was stopped")
                Native.sink = Session(surface, listener)
                starting = result
            }
            Dispatchers.IO.asExecutor().execute {
                result.complete(
                    with(launch) {
                        Native.start(
                            address,
                            appVersion,
                            gfeVersion,
                            rtspUrl,
                            codecModes,
                            settings.width,
                            settings.height,
                            settings.fps,
                            settings.bitrateKbps,
                            PACKET_SIZE,
                            formats,
                            inputKey,
                            inputIv,
                        )
                    },
                )
            }
            val code =
                try {
                    result.await()
                } catch (e: CancellationException) {
                    Native.interrupt()
                    throw e
                }
            if (code != 0) throw MoonlightException(failure ?: "the stream did not start (error $code)")
            // A streamer without touch is driven as a trackpad instead.
            takesTouch = Native.hostFeatures() and Native.FEATURE_TOUCH != 0
            up = true
        }

        /**
         * Ends the stream, blocking until the core and its decoders have let
         * go of the surface. Safe from any thread, more than once.
         */
        fun stop() {
            val start =
                synchronized(lock) {
                    if (stopped) return
                    stopped = true
                    starting
                }
            up = false
            // The core is not to be stopped while it starts.
            Native.interrupt()
            if (start != null && runBlocking { start.await() } == 0) Native.stop()
            Native.sink = null
            streaming.unlock()
        }

        /** Ends the desktop the host launched, after [stop]. */
        suspend fun quit() {
            check(stopped) { "quit before stop" }
            transport.get("cancel", waitForPerson = true)
        }

        /** Puts the pointer at ([x], [y]) of the stream's [width] × [height] pixels. */
        fun position(
            x: Int,
            y: Int,
            width: Int,
            height: Int,
        ) {
            if (up) {
                Native.mousePosition(
                    x.toShortClamped(),
                    y.toShortClamped(),
                    width.toShortClamped(),
                    height.toShortClamped(),
                )
            }
        }

        /** Presses or lets go of a [Mouse] button. */
        fun button(
            button: Int,
            down: Boolean,
        ) {
            if (up) Native.mouseButton(button, down)
        }

        /** Turns the wheels by [vertical] and [horizontal] 120ths of a notch, up and right positive. */
        fun scroll(
            vertical: Int,
            horizontal: Int,
        ) {
            if (up) Native.scroll(vertical.toShortClamped(), horizontal.toShortClamped())
        }

        /**
         * A touch [event] ([Touch.DOWN] and so on) of finger [pointer]
         * at ([x], [y]), each from 0 to 1 across the picture, pressed with
         * [pressure] (0 to 1, 0 unknown), its contact [major] and [minor]
         * across the picture too.
         */
        @Suppress("LongParameterList")
        fun touch(
            event: Int,
            pointer: Int,
            x: Float,
            y: Float,
            pressure: Float,
            major: Float,
            minor: Float,
        ) {
            if (up) Native.touch(event, pointer, x, y, pressure, major, minor, Native.ROTATION_UNKNOWN)
        }

        /** Every touch lifts: the view lost them. */
        fun cancelTouches() {
            if (up) Native.touch(Native.TOUCH_CANCEL_ALL, 0, 0f, 0f, 0f, 0f, 0f, Native.ROTATION_UNKNOWN)
        }

        /** Windows virtual key [virtualKey] ([Keys]) goes [down] or up, with [modifiers]. */
        fun key(
            virtualKey: Int,
            down: Boolean,
            modifiers: Int,
        ) {
            if (up) Native.key((KEY_PREFIX or virtualKey).toShort(), down, modifiers)
        }

        /** Types [text] as it is, whatever the host's keyboard layout. */
        fun text(text: String) {
            if (up && text.isNotEmpty()) Native.text(text.toByteArray())
        }

        /** The core's calls for this stream. */
        private inner class Session(
            private val surface: Surface,
            private val listener: StreamListener,
        ) : Sink {
            override fun videoSetup(
                format: Int,
                width: Int,
                height: Int,
                fps: Int,
            ) = attempt { video = Video(surface, format, width, height, fps) { listener.ended(it) } }

            override fun videoSubmit(
                frame: ByteArray,
                config: Int,
                length: Int,
                idr: Boolean,
                number: Int,
                presentationUs: Long,
            ) = video?.submit(frame, config, length, idr, presentationUs) ?: Native.DR_OK

            override fun videoStop() {
                video?.stop()
            }

            override fun videoCleanup() {
                video?.release()
                video = null
            }

            override fun audioInit(
                channels: Int,
                sampleRate: Int,
                samplesPerFrame: Int,
            ) = attempt { synchronized(lock) { audio = Audio(channels, sampleRate, samplesPerFrame, muted) } }

            override fun audioPlay(
                pcm: ShortArray,
                samples: Int,
            ) {
                audio?.play(pcm, samples)
            }

            override fun audioStop() {
                audio?.stop()
            }

            override fun audioCleanup() {
                // Not while a mute is being set on it.
                synchronized(lock) {
                    audio?.release()
                    audio = null
                }
            }

            override fun stageStarting(stage: Int) {
                Log.i(TAG, "${Native.stageName(stage)}…")
            }

            override fun stageFailed(
                stage: Int,
                error: Int,
            ) {
                if (failure == null) failure = "${Native.stageName(stage)} failed (error $error)"
            }

            override fun started() = Unit

            override fun terminated(error: Int) {
                if (up) listener.ended(ending(error))
            }

            override fun statusChanged(poor: Boolean) = listener.poor(poor)

            /** 0 if it worked, else -1 with [failure] said. */
            private inline fun attempt(block: () -> Unit): Int =
                try {
                    block()
                    0
                } catch (e: Exception) {
                    Log.e(TAG, "the stream could not be set up", e)
                    failure = e.message
                    -1
                }
        }

        private fun ending(error: Int) =
            when (error) {
                0 -> "the host ended the stream"
                ERROR_NO_VIDEO_TRAFFIC -> "no video arrived from the host"
                ERROR_NO_VIDEO_FRAME -> "the host sent no picture"
                else -> "the stream broke (error $error)"
            }
    }

    companion object {
        private const val TAG = "moonlight"
        private const val PREFS = "moonlight"
        private const val UNIQUE_ID = "unique_id"
        private const val UNIQUE_ID_BYTES = 8
        private const val CERT = "cert."
        private const val TOUCH = "touch."
        private const val MUTED = "muted."
        private const val DESKTOP = "Desktop"
        private const val INPUT_KEY = 16

        /** Two channels, front left and right: `(mask << 16) | channels`. */
        private const val STEREO = (0x3 shl 16) or 2

        /** Under the Tailnet's 1280-byte tunnel MTU. */
        private const val PACKET_SIZE = 1024
        private const val KEY_PREFIX = 0x8000
        private const val ERROR_NO_VIDEO_TRAFFIC = -100
        private const val ERROR_NO_VIDEO_FRAME = -101
        private const val PIN_DIGITS = 4

        /** The process's one stream at a time. */
        private val streaming = Mutex()

        /** A fresh PIN: four digits. */
        fun newPin(): String {
            val random = SecureRandom()
            return (1..PIN_DIGITS).joinToString("") { random.nextInt(10).toString() }
        }

        /** The core's `&k=v&…` as pairs. */
        internal fun query(raw: String): List<Pair<String, String>> =
            raw
                .split('&')
                .filter { it.isNotEmpty() }
                .map { it.substringBefore('=') to it.substringAfter('=', "") }
    }
}

private fun Int.toShortClamped(): Short = coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
