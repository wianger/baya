package dev.wianger.collie.moonlight

/**
 * Interruptions of the thread a teardown runs on: taken aside while it
 * runs, so every step happens, and given back once it is done.
 */
internal class Interrupts {
    private var seen = false

    /** Takes an interruption aside, if there is one. */
    fun clear() {
        if (Thread.interrupted()) seen = true
    }

    /** Notes an interruption a wait was woken by. */
    fun noted() {
        seen = true
    }

    /** The thread is interrupted again if it was meanwhile. */
    fun restore() {
        if (seen) Thread.currentThread().interrupt()
    }
}

/**
 * A stream's teardown, in order, each step whatever the one before came
 * to, and none cut short by an interruption.
 *
 * 1. The decoder goes, and with it the surface ([freeSurface]: true once
 *    none is on it), told at once to [surfaceFreed]. One that throws, even
 *    an [Error], counts as not let go and leaves the core unsafe.
 * 2. The input's thread is waited for, up to [inputWithin] ms
 *    ([inputDone]). One still sending may be inside the core: the core is
 *    then never stopped under it.
 * 3. The core is stopped ([stopCore]: why it is not safe to start again,
 *    such as a start that threw partway, or null).
 * 4. A decoder the core's cleanup could not let go of either is tried
 *    once more.
 *
 * All clean, the stream lets go ([release]: the process's one stream is
 * free). Anything else leaves the core in a state no stream may enter:
 * [quarantine] says why, and nothing is let go. It is settled once, by
 * whichever comes first: the end of [run], or [overdue] (a watchdog's,
 * for a step that never returns); a teardown that ends after it was said
 * overdue lets nothing go.
 */
internal class Teardown(
    private val freeSurface: () -> Boolean,
    private val surfaceFreed: (Boolean) -> Unit,
    private val inputDone: (Long) -> Boolean,
    private val stopCore: (Interrupts) -> String?,
    private val release: () -> Unit,
    private val quarantine: (String) -> Unit,
    private val inputWithin: Long = INPUT_JOIN_MS,
) {
    private val settled =
        java.util.concurrent.atomic
            .AtomicBoolean(false)

    @Suppress("TooGenericExceptionCaught")
    fun run() {
        val interrupts = Interrupts()
        try {
            var broke: String? = null
            val freed =
                try {
                    freeSurface()
                } catch (e: Throwable) {
                    broke = "the decoder failed as it let go: ${e.message ?: e.javaClass.simpleName}"
                    false
                }
            surfaceFreed(freed)
            interrupts.clear()
            val why =
                try {
                    if (!inputDone(inputWithin)) {
                        "the input's thread was still sending as the stream ended"
                    } else {
                        interrupts.clear()
                        val unsafe = stopCore(interrupts)
                        interrupts.clear()
                        val freedAfter = freeSurface()
                        broke ?: unsafe ?: if (freedAfter) null else "the decoder did not let go"
                    }
                } catch (e: Throwable) {
                    "the core did not stop cleanly: ${e.message ?: e.javaClass.simpleName}"
                }
            interrupts.clear()
            if (settled.compareAndSet(false, true)) {
                if (why == null) release() else quarantine(why)
            }
        } finally {
            interrupts.restore()
        }
    }

    /**
     * The teardown has not ended in time: the core is quarantined now,
     * unless it was settled already. From any thread.
     */
    fun overdue(within: Long) {
        if (settled.compareAndSet(false, true)) {
            quarantine("the stream did not finish ending within $within ms")
        }
    }

    companion object {
        /** How long a teardown waits for the input's thread before it gives the core up. */
        const val INPUT_JOIN_MS = 3_000L

        /** How long a whole teardown may take before it is said overdue. */
        const val TEARDOWN_MOST_MS = 10_000L
    }
}
