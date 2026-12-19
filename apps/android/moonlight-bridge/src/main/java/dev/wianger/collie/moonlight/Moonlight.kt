package dev.wianger.collie.moonlight

import android.content.Context
import android.util.Log
import android.view.Surface
import androidx.core.content.edit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.io.ByteArrayInputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.security.GeneralSecurityException
import java.security.ProviderException
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.util.Base64
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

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

    private suspend fun transport(
        streamer: Streamer,
        pinned: X509Certificate?,
        identity: KeystoreIdentity,
    ) = withContext(Dispatchers.IO) {
        HttpTransport(streamer.address, streamer.httpPort, identity, uniqueId, pinned)
    }

    /** This phone's key and certificate; the key store's failures said as such. */
    private suspend fun identity(): KeystoreIdentity =
        withContext(Dispatchers.IO) {
            try {
                KeystoreIdentity.load()
            } catch (e: GeneralSecurityException) {
                throw KeystoreFailure(e)
            } catch (e: ProviderException) {
                throw KeystoreFailure(e)
            } catch (e: IOException) {
                throw KeystoreFailure(e)
            }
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

    /** The certificate pinned for [streamer], if one is kept; one that does not read is forgotten. */
    private fun pinned(streamer: Streamer): X509Certificate? {
        val kept = prefs.getString(CERT + streamer.id, null) ?: return null
        return try {
            CertificateFactory.getInstance("X.509").generateCertificate(
                ByteArrayInputStream(Base64.getDecoder().decode(kept)),
            ) as X509Certificate
        } catch (e: IllegalArgumentException) {
            unreadable(streamer, kept, e)
        } catch (e: CertificateException) {
            unreadable(streamer, kept, e)
        } catch (e: ClassCastException) {
            unreadable(streamer, kept, e)
        }
    }

    private fun unreadable(
        streamer: Streamer,
        kept: String,
        e: Exception,
    ): X509Certificate? {
        Log.w(TAG, "a kept pairing did not read; it is forgotten", e)
        forget(streamer.id, kept)
        return null
    }

    /** Forgets the pairing kept for streamer [id] if it is still [kept]: a newer one stays. */
    private fun forget(
        id: String,
        kept: String,
    ) = synchronized(prefs) {
        if (prefs.getString(CERT + id, null) == kept) prefs.edit(commit = true) { remove(CERT + id) }
    }

    private fun forget(
        id: String,
        cert: X509Certificate,
    ) = forget(id, encoded(cert))

    /** Forgets the pairing with streamer [id]: the next stream pairs afresh. */
    fun unpair(id: String) = synchronized(prefs) { prefs.edit(commit = true) { remove(CERT + id) } }

    /**
     * Whether the host's streamer and this phone are paired; forgets a
     * pairing the streamer says it does not have, and only then.
     */
    suspend fun paired(streamer: Streamer): Boolean =
        bridged {
            val pinned = pinned(streamer) ?: return@bridged false
            val status =
                try {
                    transport(streamer, pinned, identity()).get("serverinfo")["PairStatus"]
                } catch (_: NotPaired) {
                    UNPAIRED
                }
            when (status) {
                PAIRED -> true
                UNPAIRED -> {
                    forget(streamer.id, pinned)
                    false
                }
                else -> throw MoonlightException("the host's streamer did not say whether it is paired")
            }
        }

    /**
     * Pairs with the host's streamer by [pin] under the random [attempt],
     * both of which the host must be given meanwhile; [handed] returns once
     * the host has seen the streamer keep this pairing and no older one of
     * this device's. Returns once both sides keep the pairing.
     */
    suspend fun pair(
        streamer: Streamer,
        pin: String,
        attempt: ULong,
        handed: suspend () -> Unit,
    ) = bridged {
        val identity = identity()
        val cert = Pairing(transport(streamer, null, identity), identity).pair(pin, attempt, handed)
        synchronized(prefs) { prefs.edit(commit = true) { putString(CERT + streamer.id, encoded(cert)) } }
    }

    /**
     * Launches the host's desktop at [settings], for [Connection.start] to
     * stream; [Connection.stop] must follow. The process streams one at a
     * time: the last stream is waited for a while, then [Busy]. A stream
     * that could not be ended cleanly leaves the core [Quarantined] until
     * the app restarts.
     */
    suspend fun prepare(
        streamer: Streamer,
        settings: StreamSettings,
    ): Connection =
        bridged {
            quarantined?.let { throw Quarantined(it) }
            // The permit is held as the stream's own, which its teardown
            // gives back; one taken just as the wait ran out is given back.
            val permit = Any()
            if (withTimeoutOrNull(PERMIT_WAIT) { streaming.lock(permit) } == null) {
                if (streaming.holdsLock(permit)) streaming.unlock(permit)
                throw quarantined?.let(::Quarantined) ?: Busy()
            }
            try {
                launch(streamer, settings, permit)
            } catch (e: Throwable) {
                streaming.unlock(permit)
                throw e
            }
        }

    private suspend fun launch(
        streamer: Streamer,
        settings: StreamSettings,
        permit: Any,
    ): Connection {
        val pinned = pinned(streamer) ?: throw NotPaired("the host's streamer is not paired with this phone")
        val transport = transport(streamer, pinned, identity())
        val info = transport.get("serverinfo")
        when (info["PairStatus"]) {
            PAIRED -> Unit
            UNPAIRED -> {
                forget(streamer.id, pinned)
                throw NotPaired("the host's streamer is not paired with this phone")
            }
            else -> throw MoonlightException("the host's streamer did not say whether it is paired")
        }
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
        if (info["currentgame"] != "0") transport.get("cancel", call = Call.Session)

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
                call = Call.Session,
            )
        if (launched["gamesession"].let { it == null || it == "0" }) {
            throw MoonlightException("the host's streamer did not launch its desktop")
        }
        return Connection(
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
            permit,
        )
    }

    /** Every failure of a public call as a [MoonlightException]; cancellation as itself. */
    @Suppress("TooGenericExceptionCaught")
    private inline fun <T> bridged(block: () -> T): T =
        try {
            block()
        } catch (e: CancellationException) {
            throw e
        } catch (e: MoonlightException) {
            throw e
        } catch (e: Exception) {
            throw MoonlightException(e.message ?: e.javaClass.simpleName, e)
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
     * A desktop launched for this phone: [start] streams it into a surface,
     * [stop] ends the stream from any thread at any time. It holds the
     * process's one stream until everything has let go.
     */
    class Connection internal constructor(
        private val launch: Launch,
        /** The process's streaming permit, held as this stream's. */
        private val permit: Any,
    ) {
        private val lock = Any()
        private var stopping = false
        private var starting: CompletableDeferred<Int>? = null

        /** What the core was told this connection is, by [Native.nextGeneration]. */
        private var generation = 0L
        private var listener: StreamListener? = null

        /** The first end heard, whether the stream was up yet or not. */
        private var ended: String? = null

        @Volatile
        private var video: Video? = null
        private var audio: Audio? = null

        @Volatile
        private var failure: String? = null

        /**
         * Input reaches the core only while up. Going down never waits for
         * input under way: the core outlives it, stopped only once the
         * input's thread is done ([tearDown]).
         */
        @Volatile
        private var up = false

        /**
         * The stream's input, in order, by a thread of its own. A failure
         * is told from another thread: whoever hears it may stop the stream,
         * which waits for this one.
         */
        private val queue =
            Input(
                ::deliver,
                fail = { why -> Dispatchers.Default.asExecutor().execute { terminated(why) } },
                note = { Log.i(TAG, it) },
            )

        /**
         * The surface's first teardown: true once no decoder is on it and
         * none will be; false if letting go of the decoder failed.
         */
        private val surfaceFree = CompletableDeferred<Boolean>()

        /** Held while a decoder is made on the surface, and while the surface is let go. */
        private val onSurface = Any()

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
         * Streams into [surface], which [stop] lets go of: returns once
         * pictures flow. Stopped meanwhile, or ended before it was up, it
         * throws; whatever it comes to, [stop] follows.
         */
        suspend fun start(
            surface: Surface,
            listener: StreamListener,
        ) {
            val result = CompletableDeferred<Int>()
            synchronized(lock) {
                if (stopping) throw CancellationException("the stream was stopped")
                check(starting == null) { "a stream starts once" }
                this.listener = listener
                generation = Native.nextGeneration()
                Native.bound = Bound(generation, Session(surface))
                starting = result
            }
            try {
                Dispatchers.IO.asExecutor().execute { result.complete(begin()) }
            } catch (e: RejectedExecutionException) {
                result.completeExceptionally(e)
            }
            val code =
                try {
                    result.await()
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    throw MoonlightException("the stream did not start: ${e.message}", e)
                }
            if (code == NOT_BEGUN) throw CancellationException("the stream was stopped")
            if (code != 0) throw MoonlightException(failure ?: "the stream did not start (error $code)")
            synchronized(lock) {
                if (stopping) throw CancellationException("the stream was stopped")
                ended?.let { throw MoonlightException(it) }
                // A streamer without touch is driven as a trackpad instead.
                takesTouch = Native.hostFeatures() and Native.FEATURE_TOUCH != 0
                up = true
            }
            queue.start()
        }

        /** The core's start, on an IO thread; never begun once stopped. */
        @Suppress("TooGenericExceptionCaught")
        private fun begin(): Int =
            try {
                if (synchronized(lock) { stopping }) {
                    NOT_BEGUN
                } else {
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
                            synchronized(lock) { generation },
                        )
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "the core did not start", e)
                failure = e.message
                START_THREW
            }

        /**
         * The stream ended without being stopped, said by the core or the
         * decoder: told once, and only once it is up; before, the start is
         * interrupted and throws it.
         */
        private fun terminated(why: String) {
            val tell =
                synchronized(lock) {
                    if (ended != null || stopping) return
                    ended = why
                    if (up) {
                        listener
                    } else {
                        Native.interrupt()
                        null
                    }
                }
            tell?.ended(why)
        }

        /**
         * Ends the stream: at once it takes no more input and draws no more
         * into the surface; the core is stopped on a thread of its own
         * ([Teardown]). Safe from any thread, more than once.
         */
        fun stop() {
            synchronized(lock) {
                if (stopping) return
                stopping = true
                video?.halt()
                up = false
            }
            // Never waits: the input's thread is waited for by the teardown.
            queue.halt()
            val down = tearDown()
            // Armed first: a step that never returns is still settled.
            val watch =
                watchdog.schedule(
                    { down.overdue(Teardown.TEARDOWN_MOST_MS) },
                    Teardown.TEARDOWN_MOST_MS,
                    TimeUnit.MILLISECONDS,
                )
            teardown.execute {
                down.run()
                watch.cancel(false)
            }
        }

        private fun tearDown() =
            Teardown(
                freeSurface = ::letGoOfVideo,
                surfaceFreed = { surfaceFree.complete(it) },
                inputDone = queue::join,
                stopCore = { interrupts ->
                    val start = synchronized(lock) { starting }
                    val code = if (start == null) NOT_BEGUN else settled(start, interrupts)
                    if (code == 0) Native.stop()
                    startLeft(code, failure)
                },
                release = {
                    val mine = synchronized(lock) { generation }
                    if (Native.bound?.generation == mine) Native.bound = null
                    streaming.unlock(permit)
                },
                quarantine = ::quarantine,
            )

        /**
         * The core is left in a state no stream may enter: the process's one
         * stream stays held, the core's calls still reach this connection,
         * and a decoder still held is kept, never touched again.
         */
        private fun quarantine(why: String) {
            Log.e(TAG, "$why; streams wait for the app to restart")
            synchronized(Moonlight::class) {
                if (quarantined == null) quarantined = why
                synchronized(lock) { video }?.let { stuck += it }
            }
        }

        /**
         * Lets go of the decoder, and with it the surface: true once none is
         * on it. One that fails to let go is kept, to be tried again by the
         * core's cleanup.
         */
        private fun letGoOfVideo(): Boolean =
            synchronized(onSurface) {
                val held = synchronized(lock) { video } ?: return@synchronized true
                try {
                    held.release()
                    synchronized(lock) { if (video === held) video = null }
                    true
                } catch (e: RuntimeException) {
                    Log.w(TAG, "the decoder did not let go", e)
                    false
                }
            }

        /**
         * What [start] came to. The core is interrupted until it returns:
         * a start clears the interruption as it begins. The thread's own
         * interruptions are noted in [interrupts], never cutting it short.
         */
        @OptIn(ExperimentalCoroutinesApi::class)
        private fun settled(
            start: CompletableDeferred<Int>,
            interrupts: Interrupts,
        ): Int? {
            while (!start.isCompleted) {
                Native.interrupt()
                try {
                    Thread.sleep(INTERRUPT_EVERY_MS)
                } catch (_: InterruptedException) {
                    interrupts.noted()
                }
            }
            return runCatching { start.getCompleted() }.getOrNull()
        }

        /**
         * Waits up to [within] for the stream to have let go of its surface,
         * which a stop does first; false if it has not.
         */
        fun awaitSurfaceFree(within: Duration): Boolean =
            runBlocking { withTimeoutOrNull(within) { surfaceFree.await() } } == true

        /** Puts the pointer at ([x], [y]) of the stream's [width] × [height] pixels; why not, if refused. */
        fun position(
            x: Int,
            y: Int,
            width: Int,
            height: Int,
        ): Refused? =
            queue.give(
                Event.Position(x.toShortClamped(), y.toShortClamped(), width.toShortClamped(), height.toShortClamped()),
            )

        /**
         * Presses [button] ([Mouse]) with the pointer at ([x], [y]) of the
         * stream's [width] × [height] pixels: both or neither, so a press
         * never lands where a move refused left the pointer. Why not, if
         * refused.
         */
        fun press(
            button: Int,
            x: Int,
            y: Int,
            width: Int,
            height: Int,
        ): Refused? =
            queue.giveAll(
                listOf(
                    Event.Position(
                        x.toShortClamped(),
                        y.toShortClamped(),
                        width.toShortClamped(),
                        height.toShortClamped(),
                    ),
                    Event.Button(button, true),
                ),
            )

        /** Presses or lets go of a [Mouse] button; why not, if a press was refused. */
        fun button(
            button: Int,
            down: Boolean,
        ): Refused? = queue.give(Event.Button(button, down))

        /**
         * Turns the wheels by [vertical] and [horizontal] 120ths of a notch,
         * up and right positive: both or neither, each wheel sent on its own.
         */
        fun scroll(
            vertical: Int,
            horizontal: Int,
        ): Refused? {
            val turns =
                listOfNotNull(
                    Event.Scroll(Event.Axis.VERTICAL, vertical).takeIf { vertical != 0 },
                    Event.Scroll(Event.Axis.HORIZONTAL, horizontal).takeIf { horizontal != 0 },
                )
            return if (turns.isEmpty()) null else queue.giveAll(turns)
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
        ): Refused? = queue.give(Event.Touch(event, pointer, x, y, pressure, major, minor))

        /** Every touch lifts: the view lost them. */
        fun cancelTouches() {
            queue.give(Event.CancelTouches)
        }

        /** Windows virtual key [virtualKey] ([Keys]) goes [down] or up, with [modifiers]; why not, if a press was refused. */
        fun key(
            virtualKey: Int,
            down: Boolean,
            modifiers: Int,
        ): Refused? = queue.give(keyEvent(virtualKey, down, modifiers))

        /**
         * Types [text] as it is, whatever the host's keyboard layout, a new
         * line as Enter: all of it or none, never a line's Enter without
         * the line before it.
         */
        fun type(text: String): Refused? {
            // Costed before anything is made: a clipboard too long for the
            // queue is refused without building its events.
            if (Input.typingCost(text) > queue.bound) return Refused.TOO_LONG
            val events = mutableListOf<Event>()
            text.split('\n').forEachIndexed { i, line ->
                if (i > 0) {
                    events += keyEvent(Keys.VK_RETURN, true, 0)
                    events += keyEvent(Keys.VK_RETURN, false, 0)
                }
                if (line.isNotEmpty()) events += Event.Text(line.toByteArray())
            }
            return if (events.isEmpty()) null else queue.giveAll(events)
        }

        private fun keyEvent(
            virtualKey: Int,
            down: Boolean,
            modifiers: Int,
        ) = Event.Key((KEY_PREFIX or virtualKey).toShort(), down, modifiers)

        /**
         * Hands [event] to the core, on the input thread: the core's answer,
         * or [Input.STOPPING] once this stream is going down.
         */
        private fun deliver(event: Event): Int {
            if (!up) return Input.STOPPING
            return when (event) {
                is Event.Position -> Native.mousePosition(event.x, event.y, event.width, event.height)
                is Event.Button -> Native.mouseButton(event.button, event.down)
                is Event.Scroll ->
                    when (event.axis) {
                        Event.Axis.VERTICAL -> Native.scroll(event.amount.toShortClamped(), 0)
                        Event.Axis.HORIZONTAL -> Native.scroll(0, event.amount.toShortClamped())
                    }
                is Event.Touch ->
                    with(event) {
                        Native.touch(this.event, pointer, x, y, pressure, major, minor, Native.ROTATION_UNKNOWN)
                    }
                Event.CancelTouches ->
                    Native.touch(Native.TOUCH_CANCEL_ALL, 0, 0f, 0f, 0f, 0f, 0f, Native.ROTATION_UNKNOWN)
                is Event.Key -> Native.key(event.code, event.down, event.modifiers)
                is Event.Text -> Native.text(event.utf8)
            }
        }

        /** The core's calls for this stream. */
        private inner class Session(
            private val surface: Surface,
        ) : Sink {
            override fun videoSetup(
                format: Int,
                width: Int,
                height: Int,
                fps: Int,
            ) = attempt {
                // Never into a surface being let go: a stop lets go of the
                // surface only once a decoder being made is either kept, to
                // be let go of with it, or refused.
                synchronized(onSurface) {
                    if (synchronized(lock) { stopping }) throw MoonlightException("the stream was stopped")
                    val made = Video(surface, format, width, height, fps, this@Connection::terminated)
                    val kept = synchronized(lock) { made.takeUnless { stopping }?.also { video = it } }
                    if (kept == null) {
                        try {
                            made.release()
                        } catch (e: RuntimeException) {
                            // Kept, for the teardown to try again.
                            synchronized(lock) { video = made }
                            Log.w(TAG, "a decoder made as the stream stopped did not let go", e)
                        }
                        throw MoonlightException("the stream was stopped")
                    }
                }
            }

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

            /** Also after a setup the core did not go on with: the decoder is stopped first, if it was not. */
            override fun videoCleanup() {
                // As a teardown lets go of it: one that fails is kept, to be
                // tried again there.
                letGoOfVideo()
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

            override fun terminated(error: Int) = this@Connection.terminated(ending(error))

            override fun statusChanged(poor: Boolean) {
                synchronized(lock) { listener.takeIf { up && !stopping } }?.poor(poor)
            }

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

        /** The core's ends without video. */
        private const val ERROR_NO_VIDEO_TRAFFIC = -100
        private const val ERROR_NO_VIDEO_FRAME = -101
        private const val PIN_DIGITS = 4

        /** The process's one stream at a time. */
        private val streaming = Mutex()

        /** How long a launch waits for the last stream to let go. */
        private val PERMIT_WAIT = 5.seconds

        /** How often a start being stopped is interrupted again, in ms. */
        private const val INTERRUPT_EVERY_MS = 50L

        /**
         * Why the core is left alone until the app restarts, once a stream
         * could not be ended cleanly.
         */
        @Volatile
        private var quarantined: String? = null

        /** Decoders that would not let go: kept here, never touched again. */
        private val stuck = mutableListOf<Video>()

        /** The start was stopped before the core began. */
        internal const val NOT_BEGUN = Int.MIN_VALUE

        /** The core's start threw. */
        internal const val START_THREW = Int.MIN_VALUE + 1

        /**
         * Why the core is not safe to start again after a start that came to
         * [code] (null: it never ran, refused a thread), once stopped if it
         * was up: a start that threw partway may have left anything begun.
         * One never begun, up, or failed by the core's own answer is safe.
         */
        internal fun startLeft(
            code: Int?,
            failure: String?,
        ): String? =
            if (code == START_THREW) {
                "the core's start threw partway: ${failure ?: "no reason given"}"
            } else {
                null
            }

        private const val PAIRED = "1"
        private const val UNPAIRED = "0"

        /** Where streams are stopped, one after another, off any caller's thread. */
        private val teardown =
            Executors.newSingleThreadExecutor { Thread(it, "moonlight-stop").apply { isDaemon = true } }

        /** Says a teardown overdue that has not ended in time, on a thread no teardown holds. */
        private val watchdog =
            Executors.newSingleThreadScheduledExecutor { Thread(it, "moonlight-watchdog").apply { isDaemon = true } }

        private fun encoded(cert: X509Certificate): String = Base64.getEncoder().encodeToString(cert.encoded)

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
