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
 *    none is on it), told at once to [surfaceFreed].
 * 2. The input's thread is waited for, up to [inputWithin] ms
 *    ([inputDone]). One still sending may be inside the core: the core is
 *    then never stopped under it.
 * 3. The core is stopped ([stopCore]).
 * 4. A decoder the core's cleanup could not let go of either is tried
 *    once more.
 *
 * All clean, the stream lets go ([release]: the process's one stream is
 * free). Anything else leaves the core in a state no stream may enter:
 * [quarantine] says why, and nothing is let go.
 */
internal class Teardown(
    private val freeSurface: () -> Boolean,
    private val surfaceFreed: (Boolean) -> Unit,
    private val inputDone: (Long) -> Boolean,
    private val stopCore: (Interrupts) -> Unit,
    private val release: () -> Unit,
    private val quarantine: (String) -> Unit,
    private val inputWithin: Long = INPUT_JOIN_MS,
) {
    @Suppress("TooGenericExceptionCaught")
    fun run() {
        val interrupts = Interrupts()
        try {
            surfaceFreed(freeSurface())
            interrupts.clear()
            val why =
                try {
                    if (!inputDone(inputWithin)) {
                        "the input's thread was still sending as the stream ended"
                    } else {
                        interrupts.clear()
                        stopCore(interrupts)
                        interrupts.clear()
                        if (freeSurface()) null else "the decoder did not let go"
                    }
                } catch (e: Throwable) {
                    "the core did not stop cleanly: ${e.message ?: e.javaClass.simpleName}"
                }
            interrupts.clear()
            if (why == null) release() else quarantine(why)
        } finally {
            interrupts.restore()
        }
    }

    companion object {
        /** How long a teardown waits for the input's thread before it gives the core up. */
        const val INPUT_JOIN_MS = 3_000L
    }
}
