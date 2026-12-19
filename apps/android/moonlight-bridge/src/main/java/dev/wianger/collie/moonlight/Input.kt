package dev.wianger.collie.moonlight

import java.util.ArrayDeque
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/** One input for the host, as the core takes it. */
internal sealed interface Event {
    /** What it holds of the queue's bound while it waits. */
    val bytes: Int get() = EVENT_BYTES

    /** Whether the bound refuses it: a release never is, so nothing is left held down. */
    val refusable: Boolean

    /** A press, whose release must find room later: room is kept for it as the press is taken. */
    val presses: Boolean get() = false

    /** A release, which takes the room its press kept. */
    val releases: Boolean get() = false

    /** What it holds of the bound while it waits, and, for a press, the room kept for its release. */
    val holds: Int get() =
        if (presses) {
            bytes + EVENT_BYTES
        } else if (releases) {
            0
        } else {
            bytes
        }

    /** What it gives back once sent: a press keeps its release's room until the release is sent. */
    val frees: Int get() =
        if (presses) {
            bytes
        } else if (releases) {
            EVENT_BYTES
        } else {
            bytes
        }

    data class Position(
        val x: Short,
        val y: Short,
        val width: Short,
        val height: Short,
    ) : Event {
        override val refusable get() = true
    }

    data class Button(
        val button: Int,
        val down: Boolean,
    ) : Event {
        override val refusable get() = down
        override val presses get() = down
        override val releases get() = !down
    }

    /** One wheel's turn, in 120ths of a notch; turns of the same wheel waiting add up. */
    data class Scroll(
        val axis: Axis,
        val amount: Int,
    ) : Event {
        override val refusable get() = true
    }

    enum class Axis { VERTICAL, HORIZONTAL }

    data class Touch(
        val event: Int,
        val pointer: Int,
        val x: Float,
        val y: Float,
        val pressure: Float,
        val major: Float,
        val minor: Float,
    ) : Event {
        override val refusable get() = presses || moves
        override val presses get() = event == dev.wianger.collie.moonlight.Touch.DOWN
        override val releases get() = event == dev.wianger.collie.moonlight.Touch.UP

        val moves get() = event == dev.wianger.collie.moonlight.Touch.MOVE
    }

    data object CancelTouches : Event {
        override val refusable get() = false
    }

    data class Key(
        val code: Short,
        val down: Boolean,
        val modifiers: Int,
    ) : Event {
        override val refusable get() = down
        override val presses get() = down
        override val releases get() = !down
    }

    class Text(
        val utf8: ByteArray,
    ) : Event {
        override val bytes get() = EVENT_BYTES + utf8.size
        override val refusable get() = true
    }
}

/** Why input was not taken. */
enum class Refused {
    /** More than the queue ever holds: it can never be taken whole. */
    TOO_LONG,

    /** The queue is full for now: the host is not keeping up. */
    BACKED_UP,
}

/**
 * The stream's input in the order it was given, sent by one thread of its
 * own so no caller ever waits on the network. Presses, releases and text
 * keep their order; a position waiting is replaced by a later one (the
 * last before a press always goes), turns of a wheel add up, and a
 * finger's move replaces its move waiting. A full core queue is waited out
 * and the event sent again; one that cannot go for [stuck], or that the
 * core cannot take at all, ends the stream through [fail]. Everything but
 * a release waits within [bound] bytes; past it, it is refused. A press
 * is taken only with room for its release too, so releases, never
 * refused, stay within the bound. A kind of input the host does not take
 * is dropped, said once through [note].
 */
internal class Input(
    private val send: (Event) -> Int,
    private val fail: (String) -> Unit,
    private val note: (String) -> Unit = {},
    private val stuck: Long = STUCK_MS,
    private val retry: Long = RETRY_MS,
    val bound: Int = BOUND_BYTES,
) {
    private val lock = ReentrantLock()
    private val waiting = lock.newCondition()
    private val queue = ArrayDeque<Event>()
    private var held = 0
    private var closed = false
    private var sender: Thread? = null

    /** An unsupported input was said in the log once. */
    @Volatile
    private var toldUnsupported = false

    /** Begins sending: input given before waits for it. */
    fun start() {
        val thread =
            lock.withLock {
                if (closed || sender != null) return
                Thread(::run, "moonlight-input").apply { isDaemon = true }.also { sender = it }
            }
        thread.start()
    }

    /** Queues [event]; why not, if it was refused (a closed queue is [Refused.BACKED_UP]). */
    fun give(event: Event): Refused? = giveAll(listOf(event))

    /**
     * Queues [events] whole or not at all: never a part of them, so a
     * line's Enter never goes without the line.
     */
    fun giveAll(events: List<Event>): Refused? =
        lock.withLock {
            if (closed) return Refused.BACKED_UP
            if (events.size == 1 && coalesced(events[0])) return null
            if (events.size == 2 && turnedBoth(events[0], events[1])) return null
            val adds = events.filter { it.refusable }.sumOf { it.holds }
            if (adds > bound) return Refused.TOO_LONG
            if (adds > 0 && held + adds > bound) return Refused.BACKED_UP
            for (event in events) {
                queue.addLast(event)
                held += event.holds
            }
            waiting.signal()
            null
        }

    /** Stops sending at once, from any thread: what waits is dropped, and nothing waits here. */
    fun halt() {
        lock.withLock {
            closed = true
            queue.clear()
            held = 0
            waiting.signal()
        }
    }

    /**
     * Waits at most [within] ms for the sender to be done, after [halt];
     * never on the thread that sends. True once nothing is being sent.
     */
    fun join(within: Long): Boolean {
        val thread = lock.withLock { sender } ?: return true
        if (thread == Thread.currentThread()) return true
        // The whole wait, whatever interrupts it; an interruption is given
        // back once it is over.
        val until = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(within)
        var interrupted = false
        while (thread.isAlive) {
            val left = TimeUnit.NANOSECONDS.toMillis(until - System.nanoTime())
            if (left <= 0) break
            try {
                thread.join(left)
            } catch (_: InterruptedException) {
                interrupted = true
            }
        }
        if (interrupted) Thread.currentThread().interrupt()
        return !thread.isAlive
    }

    /** Merges [event] into what waits last, if it can be; under the lock. */
    private fun coalesced(event: Event): Boolean {
        val last = queue.peekLast() ?: return false
        val merged =
            when {
                event is Event.Position && last is Event.Position -> event
                event is Event.Scroll && last is Event.Scroll && last.axis == event.axis ->
                    (last.amount + event.amount).takeIf { it in Short.MIN_VALUE..Short.MAX_VALUE }?.let {
                        Event.Scroll(event.axis, it)
                    }
                event is Event.Touch &&
                    event.moves &&
                    last is Event.Touch &&
                    last.moves &&
                    last.pointer == event.pointer -> event
                else -> null
            } ?: return false
        queue.pollLast()
        queue.addLast(merged)
        return true
    }

    /**
     * A turn of both wheels added to the turn of both waiting last, each
     * wheel to its own, if both sums fit; under the lock.
     */
    private fun turnedBoth(
        first: Event,
        second: Event,
    ): Boolean {
        if (first !is Event.Scroll || second !is Event.Scroll || queue.size < 2) return false
        val back = queue.descendingIterator()
        val lastSecond = back.next() as? Event.Scroll ?: return false
        val lastFirst = back.next() as? Event.Scroll ?: return false
        if (lastFirst.axis != first.axis || lastSecond.axis != second.axis) return false
        val sums = listOf(lastFirst.amount + first.amount, lastSecond.amount + second.amount)
        if (sums.any { it !in Short.MIN_VALUE..Short.MAX_VALUE }) return false
        queue.pollLast()
        queue.pollLast()
        queue.addLast(Event.Scroll(first.axis, sums[0]))
        queue.addLast(Event.Scroll(second.axis, sums[1]))
        return true
    }

    private fun run() {
        while (true) {
            val event =
                lock.withLock {
                    while (!closed && queue.isEmpty()) waiting.await()
                    if (closed) return
                    // A release with no press kept for it frees nothing more.
                    queue.removeFirst().also { held = maxOf(0, held - it.frees) }
                }
            if (!deliver(event)) return
        }
    }

    /** Sends [event], again while the core's queue is full; false once the stream ends. */
    private fun deliver(event: Event): Boolean {
        val since = System.nanoTime()
        while (true) {
            when (val code = send(event)) {
                SENT, STOPPING -> return true
                UNSUPPORTED -> {
                    if (!toldUnsupported) note("the host does not take ${event::class.simpleName}")
                    toldUnsupported = true
                    return true
                }
                FULL -> Unit
                NOT_UP -> {
                    // The core went down under a stream still up.
                    if (!halted()) fail("the stream's core is no longer up")
                    return false
                }
                OUT_OF_MEMORY -> {
                    if (!halted()) fail("the phone ran out of memory sending input")
                    return false
                }
                else -> {
                    if (!halted()) fail("input is not reaching the host (error $code)")
                    return false
                }
            }
            if (TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - since) >= stuck) {
                if (!halted()) fail("input is not reaching the host")
                return false
            }
            lock.withLock {
                if (closed) return false
                waiting.await(retry, TimeUnit.MILLISECONDS)
                if (closed) return false
            }
        }
    }

    private fun halted() = lock.withLock { closed }

    companion object {
        const val STUCK_MS = 2_000L
        const val RETRY_MS = 5L

        /** About a long paste's worth. */
        const val BOUND_BYTES = 64 * 1024

        /** The core took it. */
        const val SENT = 0

        /** The core's queue was full (`LBQ_BOUND_EXCEEDED`): waited out and sent again. */
        const val FULL = 2

        /** This stream is going down: what is sent no longer matters, which is no failure. */
        const val STOPPING = Int.MIN_VALUE

        /** The core is not up (`-2`) while the stream is: it went down under it. */
        const val NOT_UP = -2

        /** The bridge could not copy the event (`-1`, out of memory). */
        const val OUT_OF_MEMORY = -1

        /** The host does not take this kind of input (`LI_ERR_UNSUPPORTED`): dropped. */
        const val UNSUPPORTED = -5501

        /**
         * What typing [text] holds of the bound, as the stream's `type`
         * makes it (each line's UTF-8 as one event, each new line an Enter
         * pressed and let go), counted without building anything.
         */
        fun typingCost(text: String): Long {
            var cost = 0L
            var lineBytes = 0L
            var i = 0
            while (i < text.length) {
                val c = text[i]
                when {
                    c == '\n' -> {
                        if (lineBytes > 0) cost += EVENT_BYTES + lineBytes
                        lineBytes = 0
                        // The press and the room kept for its release.
                        cost += 2L * EVENT_BYTES
                    }
                    c.code < 0x80 -> lineBytes += 1
                    c.code < 0x800 -> lineBytes += 2
                    Character.isHighSurrogate(c) && i + 1 < text.length && Character.isLowSurrogate(text[i + 1]) -> {
                        lineBytes += 4
                        i++
                    }
                    else -> lineBytes += 3
                }
                i++
            }
            if (lineBytes > 0) cost += EVENT_BYTES + lineBytes
            return cost
        }
    }
}

/** What an event without text of its own holds of the bound. */
private const val EVENT_BYTES = 32
