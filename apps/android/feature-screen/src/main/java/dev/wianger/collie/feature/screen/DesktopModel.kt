package dev.wianger.collie.feature.screen

import android.util.Log
import android.view.SurfaceHolder
import androidx.lifecycle.ViewModel
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.Path
import dev.wianger.collie.moonlight.Busy
import dev.wianger.collie.moonlight.KeystoreFailure
import dev.wianger.collie.moonlight.Moonlight
import dev.wianger.collie.moonlight.MoonlightException
import dev.wianger.collie.moonlight.NotPaired
import dev.wianger.collie.moonlight.Quarantined
import dev.wianger.collie.moonlight.StreamListener
import dev.wianger.collie.moonlight.StreamSettings
import dev.wianger.collie.moonlight.Streamer
import dev.wianger.collie.moonlight.Unreachable
import dev.wianger.collie.moonlight.Unverified
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineExceptionHandler
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.random.Random
import kotlin.random.nextULong
import kotlin.time.Duration.Companion.seconds

/** Where showing a host's desktop is. */
internal sealed interface Desktop {
    /** Nothing to show into yet. */
    data object Waiting : Desktop

    /** On the way: [step] of it. */
    data class Working(
        val step: Step,
    ) : Desktop

    /** [connection] streams, and input goes to it; [poor] while the network cannot keep up. */
    data class Streaming(
        val connection: Moonlight.Connection,
        val poor: Boolean,
    ) : Desktop

    /** It failed or ended, and why; it may be tried again. */
    data class Stopped(
        val why: Why,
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

    /**
     * A stream on this phone could not be ended cleanly: none may start
     * until the app restarts, so there is nothing to try again.
     */
    data object Quarantined : Desktop
}

/** Why the desktop stopped. */
internal sealed interface Why {
    /** The host is not linked. */
    data object Offline : Why

    /** The host is reached at another address now: a stream to the old one is over. */
    data object Moved : Why

    /** The host's streamer no longer knows this phone: the next try pairs again. */
    data object NotPaired : Why

    /** The host's streamer could not be verified; pairing again may be what it takes. */
    data object Unverified : Why

    /** This phone's key store failed. */
    data object Keystore : Why

    /** The host's streamer could not be reached, or did not answer in time. */
    data object Unreachable : Why

    /** The host did not answer in time. */
    data object TimedOut : Why

    /** The last stream on this phone has not let go yet. */
    data object Busy : Why

    /** The stream ended without being closed, and why, as the core says. */
    data class Ended(
        val detail: String,
    ) : Why

    /** Something else went wrong, said as it was. */
    data class Failed(
        val detail: String,
    ) : Why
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

/** A run ends, showing [shown]. */
private class Stop(
    val shown: Desktop,
) : Exception()

/** What a run that failed with this shows: a quarantine is no failure to try again. */
internal fun Throwable.shown(): Desktop = if (this is Quarantined) Desktop.Quarantined else Desktop.Stopped(why())

private fun Throwable.why(): Why =
    when (this) {
        is NotPaired -> Why.NotPaired
        is Unverified -> Why.Unverified
        is KeystoreFailure -> Why.Keystore
        is Unreachable -> Why.Unreachable
        is Busy -> Why.Busy
        else -> Why.Failed(message ?: javaClass.simpleName)
    }

/**
 * Where runs and what they leave behind (giving the host's screen back)
 * go on, past the screen that started them; nothing that fails there is
 * more than logged.
 */
private val background =
    CoroutineScope(
        SupervisorJob() + Dispatchers.Default +
            CoroutineExceptionHandler { _, e -> Log.e("desktop", "a desktop job failed", e) },
    )

/**
 * The desktop of [host] while its screen is open: each time a surface is
 * there to show it, a run asks the host for its screen and its size, the
 * surface takes that shape, the phone pairs with the host's streamer if it
 * must and streams the screen in, until the surface goes, the host is no
 * longer reached directly at the same address, or the stream ends.
 */
internal class DesktopModel(
    private val collie: Collie,
    private val moonlight: Moonlight,
    private val host: String,
) : ViewModel() {
    private val stateFlow = MutableStateFlow<Desktop>(Desktop.Waiting)
    val state: StateFlow<Desktop> = stateFlow.asStateFlow()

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
        (state.value as? Desktop.Streaming)?.connection?.muted = on
    }

    /** A surface to show into, on a phone of [width] × [height] pixels; [fit] gives it a stream's size. */
    private class Shown(
        val holder: SurfaceHolder,
        val width: Int,
        val height: Int,
        val fit: (Int, Int) -> Unit,
    )

    /** One try at showing the desktop into [into]. Its fields are the model's lock's. */
    private class Run(
        val into: Shown,
    ) {
        var job: Job? = null

        /** Ended: it shows nothing more and its stream is on its way down. */
        var ended = false

        /** The hold its start got, to be given back. */
        var hold: ULong? = null

        /** The stream it launched, to be stopped. */
        var prepared: Moonlight.Connection? = null
    }

    private val lock = Any()
    private var shown: Shown? = null
    private var current: Run? = null

    /**
     * The stream drawing into a holder's surface, from just before it starts
     * until the surface goes: a run ended meanwhile may still be letting go.
     */
    private var drawing: Pair<SurfaceHolder, Moonlight.Connection>? = null

    /** Runs set up one after another: a new one waits for the last one's calls to the host to be over. */
    private val runs = Mutex()

    /** A surface is there, on a phone of [width] × [height] pixels; [fit] gives it a stream's size. */
    fun created(
        holder: SurfaceHolder,
        width: Int,
        height: Int,
        fit: (Int, Int) -> Unit,
    ) {
        synchronized(lock) { shown = Shown(holder, width, height, fit) }
        start()
    }

    /**
     * [holder]'s surface goes: on the main thread, which returns once no
     * decoder is on it (a stop lets go of it first, before the core's own
     * stop), or after [RELEASE_WAIT] with nothing drawn since the stop.
     */
    fun destroyed(holder: SurfaceHolder) {
        val (ended, stream) =
            synchronized(lock) {
                if (shown?.holder === holder) shown = null
                val ended =
                    current?.takeIf { it.into.holder === holder }?.let {
                        current = null
                        stateFlow.value = Desktop.Waiting
                        end(it)
                    }
                ended to drawing?.takeIf { it.first === holder }?.second.also { if (it != null) drawing = null }
            }
        ended?.stop()
        stream?.stop()
        if (stream?.awaitSurfaceFree(RELEASE_WAIT) == false) Log.w(TAG, "the stream had not let go of its surface")
    }

    /** Tries again after it stopped, if there is a surface. */
    fun retry() = start()

    /** Forgets the pairing with the host's streamer and tries again, pairing afresh. */
    fun pairAgain() {
        moonlight.unpair(host)
        start()
    }

    private fun start() {
        val ended =
            synchronized(lock) {
                val into = shown ?: return
                val ended = current?.let(::end)
                val run = Run(into)
                current = run
                run.job = background.launch { runs.withLock { show(run) } }
                ended
            }
        ended?.stop()
    }

    /**
     * Ends [run], under the lock: it shows nothing more. Its stream, to be
     * stopped once the lock is let go: a stop never runs under it.
     */
    private fun end(run: Run): Moonlight.Connection? {
        run.ended = true
        run.job?.cancel()
        return run.prepared
    }

    /** Shows [state] while [run] is the one on screen. */
    private fun publish(
        run: Run,
        state: Desktop,
    ) = synchronized(lock) {
        if (current === run && !run.ended) stateFlow.value = state
    }

    /** Ends [run] showing [state], if it is still the one on screen. */
    private fun finish(
        run: Run,
        state: Desktop,
    ) {
        val ended =
            synchronized(lock) {
                if (current === run && !run.ended) {
                    stateFlow.value = state
                    end(run)
                } else {
                    null
                }
            }
        ended?.stop()
    }

    private suspend fun show(run: Run) {
        try {
            publish(run, Desktop.Working(Step.Starting))
            val target = direct()
            coroutineScope {
                launch { watch(target) }
                stream(run, target)
            }
        } catch (e: Stop) {
            finish(run, e.shown)
        } catch (e: CancellationException) {
            throw e
        } catch (e: MoonlightException) {
            Log.w(TAG, "the desktop stopped", e)
            finish(run, e.shown())
        } catch (
            @Suppress("TooGenericExceptionCaught") e: Exception,
        ) {
            Log.e(TAG, "the desktop failed", e)
            finish(run, e.shown())
        } finally {
            withContext(NonCancellable) { cleanUp(run) }
        }
    }

    /** The host once it is linked and its path known, if that path is direct; else why not. */
    private suspend fun direct(): Host {
        val known =
            withTimeoutOrNull(PATH_WAIT) {
                collie.hosts.first { now ->
                    now.hosts.firstOrNull { it.id == host }.let { it == null || !it.linked || it.path != null }
                }
            } ?: throw Stop(Desktop.Stopped(Why.TimedOut))
        val target = known.hosts.firstOrNull { it.id == host }
        if (target == null || !target.linked) throw Stop(Desktop.Stopped(Why.Offline))
        if (target.path != Path.Direct) throw Stop(Desktop.Relayed)
        return target
    }

    /** Returns, ending the run, once [target] is no longer reached directly at its address. */
    private suspend fun watch(target: Host): Nothing {
        val now =
            collie.hosts.first { now ->
                now.hosts.firstOrNull { it.id == host }.let {
                    it == null || !it.linked || it.path != Path.Direct || it.address != target.address
                }
            }
        val there = now.hosts.firstOrNull { it.id == host }
        throw Stop(
            when {
                there == null || !there.linked -> Desktop.Stopped(Why.Offline)
                there.address != target.address -> Desktop.Stopped(Why.Moved)
                else -> Desktop.Relayed
            },
        )
    }

    private suspend fun stream(
        run: Run,
        target: Host,
    ): Nothing {
        val screen = screenStart(run)
        val into = run.into
        val settings = settingsFor(into.width, into.height, screen.width, screen.height)
        // The surface takes the stream's shape before any picture comes.
        withContext(Dispatchers.Main) {
            synchronized(
                lock,
            ) { into.fit.takeIf { current === run && !run.ended } }?.invoke(settings.width, settings.height)
        }
        val streamer = Streamer(host, target.address, screen.port)
        if (!moonlight.paired(streamer)) {
            publish(run, Desktop.Working(Step.Pairing))
            pair(streamer, screen.hold)
        }

        publish(run, Desktop.Working(Step.Launching))
        val launched = moonlight.prepare(streamer, settings)
        launched.muted = muted.value
        val late =
            synchronized(lock) {
                run.prepared = launched
                // Ended while it launched: the surface is not this run's to draw into.
                run.ended.also { if (!it) drawing = into.holder to launched }
            }
        if (late) {
            launched.stop()
            throw CancellationException("the desktop was closed")
        }
        publish(run, Desktop.Working(Step.Connecting))
        launched.start(into.holder.surface, Listener(run, launched))
        // A mute chosen while it started.
        launched.muted = muted.value
        publish(run, Desktop.Streaming(launched, poor = false))
        awaitCancellation()
    }

    /**
     * Asks the host for its screen. The ask is the model's to finish, not
     * the run's: a run that stops waiting (it ended, or the host took too
     * long) leaves it be, and a screen that comes after is given back.
     */
    private suspend fun screenStart(run: Run): Outcome.Screen {
        val asked = Asked()
        background.launch {
            try {
                val answer = collie.screenStart(host)
                val late =
                    synchronized(asked) {
                        if (!asked.abandoned) asked.answer = answer
                        asked.abandoned
                    }
                if (late && answer is Outcome.Screen) giveBack(answer.hold)
            } finally {
                asked.done.complete(Unit)
            }
        }
        val answer =
            try {
                withTimeout(SCREEN_START) { asked.done.await() }
                synchronized(asked) { asked.answer }
            } catch (e: CancellationException) {
                val came =
                    synchronized(asked) {
                        asked.abandoned = true
                        asked.answer
                    }
                if (came is Outcome.Screen) giveBack(came.hold)
                if (e is TimeoutCancellationException) throw Stop(Desktop.Stopped(Why.TimedOut))
                throw e
            }
        return when (answer) {
            is Outcome.Screen -> answer.also { synchronized(lock) { run.hold = it.hold } }
            is Outcome.Refused -> throw Stop(Desktop.Refused(answer))
            else -> throw Stop(Desktop.Stopped(Why.Failed("the host answered $answer")))
        }
    }

    /** The host's answer to a start, unless the run stopped waiting for it first. */
    private class Asked {
        var answer: Outcome? = null
        var abandoned = false
        val done = CompletableDeferred<Unit>()
    }

    /** Pairs with a PIN the phone makes up, which the host hands its streamer. */
    private suspend fun pair(
        streamer: Streamer,
        hold: ULong,
    ) = try {
        withTimeout(PAIRING) {
            coroutineScope {
                val pin = Moonlight.newPin()
                val attempt = Random.nextULong()
                // The host's answer, awaited before the streamer takes the
                // pairing; a refusal ends the pairing at once.
                val handed =
                    async {
                        when (val answer = collie.screenPair(host, hold, pin, attempt)) {
                            Outcome.Done -> Unit
                            is Outcome.Refused -> throw Stop(Desktop.Refused(answer))
                            else -> throw Stop(Desktop.Stopped(Why.Failed("the host answered $answer")))
                        }
                    }
                moonlight.pair(streamer, pin, attempt) { handed.await() }
            }
        }
    } catch (_: TimeoutCancellationException) {
        throw Stop(Desktop.Stopped(Why.TimedOut))
    }

    /**
     * Stops [run]'s stream and gives back its hold on the host's screen. The
     * host ends what streams, and only while the hold is the last start's: a
     * stop heard after a new start leaves the new stream be. Never Sunshine's
     * own cancel from here, which knows no starts and would end whichever
     * stream is up.
     */
    private suspend fun cleanUp(run: Run) {
        val (prepared, hold) = synchronized(lock) { run.prepared to run.hold }
        prepared?.stop()
        hold?.let { giveBack(it) }
    }

    private suspend fun giveBack(hold: ULong) {
        when (val stopped = withTimeoutOrNull(SCREEN_STOP) { collie.screenStop(host, hold) }) {
            null -> Log.w(TAG, "the host did not say its screen went")
            is Outcome.Refused -> Log.w(TAG, "the host's screen did not go: ${stopped.detail}")
            else -> Unit
        }
    }

    /** What [stream] of [run] says, while the run is on screen. */
    private inner class Listener(
        private val run: Run,
        private val stream: Moonlight.Connection,
    ) : StreamListener {
        override fun ended(why: String) = finish(run, Desktop.Stopped(Why.Ended(why)))

        override fun poor(poor: Boolean) {
            synchronized(lock) {
                val now = stateFlow.value
                if (current === run && !run.ended && now is Desktop.Streaming && now.connection === stream) {
                    stateFlow.value = Desktop.Streaming(stream, poor)
                }
            }
        }
    }

    override fun onCleared() {
        val ended =
            synchronized(lock) {
                current?.let(::end).also { current = null }
            }
        ended?.stop()
    }

    private companion object {
        const val TAG = "desktop"
        val PAIRING = 60.seconds

        /** How long the host has to give its screen. */
        val SCREEN_START = 30.seconds

        /** How long the host has to say its screen went. */
        val SCREEN_STOP = 10.seconds

        /** How long the path to a linked host may stay unknown. */
        val PATH_WAIT = 10.seconds

        /** How long a surface going waits for its stream to let go. */
        val RELEASE_WAIT = 2.seconds
    }
}
