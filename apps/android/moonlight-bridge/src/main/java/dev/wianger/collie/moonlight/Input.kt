package dev.wianger.collie.moonlight

import java.util.ArrayDeque
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/** One input for the host, as the core takes it. */
internal sealed interface Event {
    /** What it holds of the queue's bound while it waits. */
    val bytes: Int get() = EVENT_BYTES

    /** A press, a move or text: refused when the queue is full. A release never is. */
    val refusable: Boolean

    data class Position(
        val x: Short,
        val y: Short,
        val width: Short,
        val height: Short,
    ) : Event {
        override val refusable get() = false
    }

    data class Button(
        val button: Int,
        val down: Boolean,
    ) : Event {
        override val refusable get() = down
    }

    /** In 120ths of a notch; waiting ones add up. */
    data class Scroll(
        val vertical: Int,
        val horizontal: Int,
    ) : Event {
        override val refusable get() = false
    }

    data class Touch(
        val event: Int,
        val pointer: Int,
        val x: Float,
        val y: Float,
        val pressure: Float,
        val major: Float,
        val minor: Float,
    ) : Event {
        override val refusable get() = event == dev.wianger.collie.moonlight.Touch.DOWN || moves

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
    }

    class Text(
        val utf8: ByteArray,
    ) : Event {
        override val bytes get() = EVENT_BYTES + utf8.size
        override val refusable get() = true
    }
}

/**
 * The stream's input in the order it was given, sent by one thread of its
 * own so no caller ever waits on the network. Presses, releases and text
 * keep their order; a position waiting is replaced by a later one (the
 * last before a press always goes), turns of the wheel add up, and a
 * finger's move replaces its move waiting. A full core queue is waited out
 * and the event sent again; one that cannot go for [stuck] ends the stream
 * through [fail]. Presses, moves and text wait at most [bound] bytes; past
 * it they are refused, while a release is always kept.
 */
internal class Input(
    private val send: (Event) -> Int,
    private val fail: (String) -> Unit,
    private val stuck: Long = STUCK_MS,
    private val retry: Long = RETRY_MS,
    private val bound: Int = BOUND_BYTES,
) {
    private val lock = ReentrantLock()
    private val waiting = lock.newCondition()
    private val queue = ArrayDeque<Event>()
    private var held = 0
    private var closed = false
    private var sender: Thread? = null

    /** Begins sending: input given before waits for it. */
    fun start() {
        val thread =
            lock.withLock {
                if (closed || sender != null) return
                Thread(::run, "moonlight-input").apply { isDaemon = true }.also { sender = it }
            }
        thread.start()
    }

    /** Queues [event]; false if the queue was full and refused it. */
    fun give(event: Event): Boolean =
        lock.withLock {
            if (closed) return false
            if (coalesced(event)) return true
            if (event.refusable && held + event.bytes > bound) return false
            queue.addLast(event)
            held += event.bytes
            waiting.signal()
            true
        }

    /** Stops sending; what waits is dropped. Waits for an event being sent. */
    fun close() {
        val thread =
            lock.withLock {
                closed = true
                queue.clear()
                held = 0
                waiting.signal()
                sender
            }
        if (thread != null && thread != Thread.currentThread()) thread.join()
    }

    /** Merges [event] into the last one waiting, if it can be; under the lock. */
    private fun coalesced(event: Event): Boolean {
        val last = queue.peekLast() ?: return false
        val merged =
            when {
                event is Event.Position && last is Event.Position -> event
                event is Event.Scroll && last is Event.Scroll -> added(last, event)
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

    private fun run() {
        while (true) {
            val event =
                lock.withLock {
                    while (!closed && queue.isEmpty()) waiting.await()
                    if (closed) return
                    queue.removeFirst().also { held -= it.bytes }
                }
            if (!deliver(event)) return
        }
    }

    /** Sends [event], again while the core's queue is full; false once the stream ends. */
    private fun deliver(event: Event): Boolean {
        val since = System.nanoTime()
        while (true) {
            if (send(event) !in RETRIED) return true
            if (TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - since) >= stuck) {
                fail("input is not reaching the host")
                return false
            }
            lock.withLock {
                if (closed) return false
                waiting.await(retry, TimeUnit.MILLISECONDS)
                if (closed) return false
            }
        }
    }

    companion object {
        const val STUCK_MS = 2_000L
        const val RETRY_MS = 5L

        /** About a long paste's worth. */
        const val BOUND_BYTES = 64 * 1024

        /** The core's queue was full ([LBQ_BOUND_EXCEEDED]) or had no room to allocate. */
        val RETRIED = setOf(2, -1)
    }
}

/** What an event without text of its own holds of the bound. */
private const val EVENT_BYTES = 32

/** Two turns as one, if the sum still fits the wire's 16 bits. */
private fun added(
    a: Event.Scroll,
    b: Event.Scroll,
): Event.Scroll? {
    val vertical = a.vertical + b.vertical
    val horizontal = a.horizontal + b.horizontal
    val fits = { n: Int -> n in Short.MIN_VALUE..Short.MAX_VALUE }
    return if (fits(vertical) && fits(horizontal)) Event.Scroll(vertical, horizontal) else null
}
