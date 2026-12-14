package dev.wianger.collie.feature.screen

import android.util.Log
import android.view.SurfaceHolder
import androidx.lifecycle.ViewModel
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.Path
import dev.wianger.collie.moonlight.Moonlight
import dev.wianger.collie.moonlight.MoonlightException
import dev.wianger.collie.moonlight.StreamListener
import dev.wianger.collie.moonlight.StreamSettings
import dev.wianger.collie.moonlight.Streamer
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlin.time.Duration.Companion.seconds

/** Where showing a host's desktop is. */
internal sealed interface Desktop {
    /** Nothing to show into yet. */
    data object Waiting : Desktop

    /** On the way: [step] of it. */
    data class Working(
        val step: Step,
    ) : Desktop

    data class Streaming(
        val poor: Boolean,
    ) : Desktop

    /** It failed or ended, and why; it may be tried again. */
    data class Stopped(
        val why: String,
    ) : Desktop

    /** The host would not serve its screen, and why; it may be tried again. */
    data class Refused(
        val refused: Outcome.Refused,
    ) : Desktop

    /**
     * The phone reaches the host through a relay, where a stream would show
     * nothing and slow everything else down; it may be tried again once the
     * path is direct.
     */
    data object Relayed : Desktop
}

internal enum class Step { Starting, Pairing, Launching, Connecting }

/**
 * The stream of a host's [screenWidth] × [screenHeight] screen on a phone
 * of [width] × [height] pixels: the host's shape, as large as the phone
 * shows it and never larger than the host's screen, as smooth as the phone
 * shows it. Only ever direct (design §8).
 */
internal fun settingsFor(
    width: Int,
    height: Int,
    screenWidth: Int,
    screenHeight: Int,
): StreamSettings {
    val (w, h) =
        when {
            screenWidth <= width && screenHeight <= height -> screenWidth to screenHeight
            // Narrower than the phone, for its height: as wide as the phone.
            width.toLong() * screenHeight <= height.toLong() * screenWidth ->
                width to (screenHeight.toLong() * width / screenWidth).toInt()
            else -> (screenWidth.toLong() * height / screenHeight).toInt() to height
        }
    // Encoders take even sides.
    return StreamSettings(w and 1.inv(), h and 1.inv(), FPS, KBPS)
}

private const val FPS = 60
private const val KBPS = 20_000

/** The host is no longer reached directly. */
private class NotDirect : Exception()

private class HostRefused(
    val refused: Outcome.Refused,
) : Exception()

/** Cleanup on the host outlives the screen that started it. */
private val background = CoroutineScope(SupervisorJob() + Dispatchers.Default)

/**
 * The desktop of [host] while its screen is open: each time a surface is
 * there to show it, the host readies its streamer and says its screen's
 * size, the surface takes that shape, the phone pairs with the streamer if
 * it must and streams the screen in; when the surface goes, so does the
 * stream.
 */
internal class DesktopModel(
    private val collie: Collie,
    private val moonlight: Moonlight,
    private val host: String,
) : ViewModel() {
    private val stateFlow = MutableStateFlow<Desktop>(Desktop.Waiting)
    val state: StateFlow<Desktop> = stateFlow.asStateFlow()

    /** The stream that input goes to, once it flows. */
    val connection = MutableStateFlow<Moonlight.Connection?>(null)

    /** Whether touches go to the host as touches; else the screen is a trackpad. Remembered per host. */
    val touch = MutableStateFlow(moonlight.prefersTouch(host))

    fun setTouch(on: Boolean) {
        touch.value = on
        moonlight.setPrefersTouch(host, on)
    }

    /** Whether the desktop's sound is silenced here. Remembered per host. */
    val muted = MutableStateFlow(moonlight.prefersMuted(host))

    fun setMuted(on: Boolean) {
        muted.value = on
        moonlight.setPrefersMuted(host, on)
        connection.value?.muted = on
    }

    private val lock = Any()
    private var surface: SurfaceHolder? = null
    private var size: Pair<Int, Int>? = null

    /** Gives the surface a stream's size, on the main thread; there while the surface is. */
    private var fit: ((Int, Int) -> Unit)? = null
    private var run: Job? = null
    private var live: Moonlight.Connection? = null

    /** One run at a time on the host: the next waits for the last to clean up. */
    private val runs = Mutex()

    /** A surface is there, on a phone of [width] × [height] pixels; [fit] gives it a stream's size. */
    fun created(
        holder: SurfaceHolder,
        width: Int,
        height: Int,
        fit: (Int, Int) -> Unit,
    ) {
        synchronized(lock) {
            surface = holder
            size = width to height
            this.fit = fit
        }
        start()
    }

    /** Blocks until the stream lets go of the surface. */
    fun destroyed() {
        val stopping =
            synchronized(lock) {
                surface = null
                fit = null
                run?.cancel()
                run = null
                live.also { live = null }
            }
        connection.value = null
        stopping?.stop()
        stateFlow.value = Desktop.Waiting
    }

    /** Tries again after it stopped, if there is a surface. */
    fun retry() = start()

    private fun start() {
        synchronized(lock) {
            val holder = surface ?: return
            val (width, height) = size ?: return
            run?.cancel()
            run = background.launch { runs.withLock { show(holder, width, height) } }
        }
    }

    private suspend fun show(
        holder: SurfaceHolder,
        width: Int,
        height: Int,
    ) {
        var hold: ULong? = null
        var prepared: Moonlight.Connection? = null
        try {
            stateFlow.value = Desktop.Working(Step.Starting)
            val target =
                collie.hosts.value.hosts
                    .firstOrNull { it.id == host }
                    ?: throw MoonlightException(OFFLINE)
            if (!target.linked) throw MoonlightException(OFFLINE)
            if (target.path != Path.Direct) throw NotDirect()
            // Seen through, or the host could hold the desktop for no one.
            val started = withContext(NonCancellable) { collie.screenStart(host) }
            val shown =
                when (started) {
                    is Outcome.Screen -> started.also { hold = it.hold }
                    is Outcome.Refused -> throw HostRefused(started)
                    else -> throw MoonlightException("the host answered $started")
                }
            val port = shown.port
            val settings = settingsFor(width, height, shown.width, shown.height)
            // The surface takes the stream's shape before any picture comes.
            withContext(Dispatchers.Main) {
                synchronized(lock) { fit.takeIf { surface === holder } }?.invoke(settings.width, settings.height)
            }
            currentCoroutineContext().ensureActive()
            val streamer = Streamer(host, target.address, port)

            if (!moonlight.paired(streamer)) {
                stateFlow.value = Desktop.Working(Step.Pairing)
                pair(streamer, shown.hold)
            }

            stateFlow.value = Desktop.Working(Step.Launching)
            val launched = moonlight.prepare(streamer, settings)
            prepared = launched
            synchronized(lock) {
                // The surface went while the desktop launched.
                if (surface !== holder) return
                live = launched
            }
            stateFlow.value = Desktop.Working(Step.Connecting)
            launched.muted = muted.value
            launched.start(holder.surface, Listener(launched))
            connection.value = launched
            // A mute chosen while it started.
            launched.muted = muted.value
            stateFlow.value = Desktop.Streaming(poor = false)
            // Until the link drops or turns to a relay; the host ends the
            // stream then too.
            val left =
                collie.hosts.first { now ->
                    now.hosts.none {
                        it.id == host &&
                            it.linked &&
                            it.path == Path.Direct
                    }
                }
            if (left.hosts.any { it.id == host && it.linked }) throw NotDirect()
            throw MoonlightException(OFFLINE)
        } catch (e: MoonlightException) {
            Log.w(TAG, "the desktop stopped", e)
            stopped(Desktop.Stopped(e.message.orEmpty()))
        } catch (e: HostRefused) {
            Log.w(TAG, "the host refused its screen: ${e.refused.detail}")
            stopped(Desktop.Refused(e.refused))
        } catch (_: NotDirect) {
            Log.i(TAG, "the host is reached through a relay")
            stopped(Desktop.Relayed)
        } finally {
            connection.value = null
            withContext(NonCancellable) { cleanUp(prepared, hold) }
        }
    }

    /** Pairs with a PIN the phone makes up, which the host hands its streamer. */
    private suspend fun pair(
        streamer: Streamer,
        hold: ULong,
    ) = try {
        withTimeout(PAIRING) {
            coroutineScope {
                val pin = Moonlight.newPin()
                val pairing = async { moonlight.pair(streamer, pin) }
                when (val handed = collie.screenPair(host, hold, pin)) {
                    Outcome.Done -> Unit
                    is Outcome.Refused -> throw HostRefused(handed)
                    else -> throw MoonlightException("the host answered $handed")
                }
                pairing.await()
            }
        }
    } catch (_: TimeoutCancellationException) {
        throw MoonlightException("pairing took too long")
    }

    /**
     * Ends this start's stream and, if it got one, its [hold] on the host's screen. The host ends
     * what streams, and only while [hold] is the last start's: a stop of this one heard after a
     * new start (a screen opened again at once) leaves the new stream be. Never Sunshine's own
     * cancel from here, which knows no starts and would end whichever stream is up.
     */
    private suspend fun cleanUp(
        prepared: Moonlight.Connection?,
        hold: ULong?,
    ) {
        synchronized(lock) { if (live === prepared) live = null }
        prepared?.stop()
        if (hold != null) {
            val stopped = collie.screenStop(host, hold)
            if (stopped is Outcome.Refused) Log.w(TAG, "the host's screen did not go: ${stopped.detail}")
        }
    }

    private fun stopped(why: Desktop) {
        synchronized(lock) {
            // Only a surface still there shows why; a new one starts afresh.
            if (surface != null) stateFlow.value = why
        }
    }

    private inner class Listener(
        private val stream: Moonlight.Connection,
    ) : StreamListener {
        override fun ended(why: String) {
            synchronized(lock) {
                if (live !== stream) return
                run?.cancel()
                run = null
            }
            stopped(Desktop.Stopped(why))
        }

        override fun poor(poor: Boolean) {
            if (stateFlow.value is Desktop.Streaming) stateFlow.value = Desktop.Streaming(poor)
        }
    }

    override fun onCleared() {
        synchronized(lock) { run?.cancel() }
    }

    private companion object {
        const val TAG = "desktop"
        const val OFFLINE = "the host is not linked"
        val PAIRING = 60.seconds
    }
}
