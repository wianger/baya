package dev.wianger.collie.moonlight

import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** A stream's teardown: in order, never under a live sender, and nothing let go that is not clean. */
class TeardownTest {
    private val steps = mutableListOf<String>()

    @After
    fun calm() {
        Thread.interrupted()
    }

    private fun teardown(
        decoder: MutableList<Boolean> = mutableListOf(true, true),
        inputDone: Boolean = true,
        stopCore: () -> Unit = {},
        interruptOnFree: Boolean = false,
    ) = Teardown(
        freeSurface = {
            steps += "free"
            if (interruptOnFree) Thread.currentThread().interrupt()
            decoder.removeAt(0)
        },
        surfaceFreed = { steps += "surface $it" },
        inputDone = {
            steps += if (Thread.currentThread().isInterrupted) "input (interrupted)" else "input"
            inputDone
        },
        stopCore = {
            steps += if (Thread.currentThread().isInterrupted) "stop (interrupted)" else "stop"
            stopCore()
        },
        release = { steps += "release" },
        quarantine = { steps += "quarantine: $it" },
    )

    @Test
    fun aCleanEndLetsGoInOrder() {
        teardown().run()
        assertEquals(listOf("free", "surface true", "input", "stop", "free", "release"), steps)
    }

    @Test
    fun aSenderStillSendingLeavesTheCoreAloneAndQuarantined() {
        teardown(inputDone = false).run()
        assertEquals(
            listOf(
                "free",
                "surface true",
                "input",
                "quarantine: the input's thread was still sending as the stream ended",
            ),
            steps,
        )
    }

    @Test
    fun aDecoderThatWillNotLetGoQuarantines() {
        teardown(decoder = mutableListOf(false, false)).run()
        assertEquals(
            listOf("free", "surface false", "input", "stop", "free", "quarantine: the decoder did not let go"),
            steps,
        )
    }

    @Test
    fun aDecoderTheCoresCleanupLetGoOfIsClean() {
        teardown(decoder = mutableListOf(false, true)).run()
        assertEquals(listOf("free", "surface false", "input", "stop", "free", "release"), steps)
    }

    @Test
    fun aCoreThatThrowsAsItStopsQuarantines() {
        teardown(stopCore = { error("stuck") }).run()
        assertEquals("quarantine: the core did not stop cleanly: stuck", steps.last())
        assertFalse("release" in steps)
    }

    @Test
    fun anInterruptionCutsNothingShortAndIsGivenBack() {
        teardown(interruptOnFree = true).run()
        assertEquals(listOf("free", "surface true", "input", "stop", "free", "release"), steps)
        assertTrue("interrupted again at the end", Thread.interrupted())
    }
}
