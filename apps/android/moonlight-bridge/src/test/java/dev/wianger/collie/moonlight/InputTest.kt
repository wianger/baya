package dev.wianger.collie.moonlight

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Collections
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** The stream's input reaches the core in order, merged only where order cannot matter. */
class InputTest {
    private val sent: MutableList<Event> = Collections.synchronizedList(mutableListOf())

    /** Holds the sender on its first event until [go] counts down, so later ones wait together. */
    private val go = CountDownLatch(1)

    private fun recording(answer: (Event) -> Int = { 0 }): (Event) -> Int =
        { event ->
            go.await(WAIT_S, TimeUnit.SECONDS)
            answer(event).also { if (it == 0) sent.add(event) }
        }

    private fun drained(input: Input) {
        val done = CountDownLatch(1)
        input.give(Event.Key(0, false, MARK))
        Thread {
            while (sent.none { it is Event.Key && it.modifiers == MARK }) Thread.sleep(1)
            done.countDown()
        }.start()
        assertTrue("the input was sent", done.await(WAIT_S, TimeUnit.SECONDS))
        sent.removeAt(sent.lastIndex)
    }

    @Test
    fun positionsMergeButTheLastBeforeAPressGoes() {
        val input = Input(recording(), {})
        input.give(Event.Button(Mouse.LEFT, false))
        input.start()
        input.give(Event.Position(1, 1, 10, 10))
        input.give(Event.Position(2, 2, 10, 10))
        input.give(Event.Button(Mouse.LEFT, true))
        input.give(Event.Position(3, 3, 10, 10))
        input.give(Event.Position(4, 4, 10, 10))
        go.countDown()
        drained(input)
        assertEquals(
            listOf(
                Event.Button(Mouse.LEFT, false),
                Event.Position(2, 2, 10, 10),
                Event.Button(Mouse.LEFT, true),
                Event.Position(4, 4, 10, 10),
            ),
            sent,
        )
        input.close()
    }

    @Test
    fun wheelTurnsAddUpAndAFingersMovesMerge() {
        val input = Input(recording(), {})
        input.give(Event.CancelTouches)
        input.start()
        input.give(Event.Scroll(120, 0))
        input.give(Event.Scroll(-40, 120))
        input.give(Event.Touch(Touch.MOVE, 1, 0.1f, 0f, 0f, 0f, 0f))
        input.give(Event.Touch(Touch.MOVE, 1, 0.2f, 0f, 0f, 0f, 0f))
        input.give(Event.Touch(Touch.MOVE, 2, 0.3f, 0f, 0f, 0f, 0f))
        input.give(Event.Touch(Touch.UP, 2, 0.3f, 0f, 0f, 0f, 0f))
        go.countDown()
        drained(input)
        assertEquals(
            listOf(
                Event.CancelTouches,
                Event.Scroll(80, 120),
                Event.Touch(Touch.MOVE, 1, 0.2f, 0f, 0f, 0f, 0f),
                Event.Touch(Touch.MOVE, 2, 0.3f, 0f, 0f, 0f, 0f),
                Event.Touch(Touch.UP, 2, 0.3f, 0f, 0f, 0f, 0f),
            ),
            sent,
        )
        input.close()
    }

    @Test
    fun aFullCoreQueueIsWaitedOutInOrder() {
        var full = 3
        val input =
            Input(
                recording { event -> if (event is Event.Key && event.down && full-- > 0) FULL else 0 },
                {},
            )
        input.start()
        go.countDown()
        input.give(Event.Key(KEY_A, true, 0))
        input.give(Event.Key(KEY_A, false, 0))
        drained(input)
        assertEquals(listOf(Event.Key(KEY_A, true, 0), Event.Key(KEY_A, false, 0)), sent)
        input.close()
    }

    @Test
    fun inputThatCannotGoEndsTheStream() {
        val ended = CountDownLatch(1)
        var why = ""
        val input =
            Input(recording { FULL }, {
                why = it
                ended.countDown()
            }, stuck = 50, retry = 1)
        input.start()
        go.countDown()
        input.give(Event.Key(KEY_A, false, 0))
        assertTrue(ended.await(WAIT_S, TimeUnit.SECONDS))
        assertEquals("input is not reaching the host", why)
        input.close()
    }

    @Test
    fun aFullQueueRefusesPressesAndKeepsReleases() {
        val input = Input(recording(), {}, bound = 100)
        input.give(Event.Key(KEY_A, true, 0))
        assertTrue(input.give(Event.Text(ByteArray(30))))
        assertFalse("past the bound", input.give(Event.Key(KEY_B, true, 0)))
        assertTrue("a release is always kept", input.give(Event.Key(KEY_A, false, 0)))
        input.start()
        go.countDown()
        drained(input)
        assertEquals(
            listOf(Event.Key(KEY_A, true, 0), Event.Text::class, Event.Key(KEY_A, false, 0)),
            sent.map {
                if (it is Event.Text) Event.Text::class else it
            },
        )
        input.close()
    }

    @Test
    fun nothingIsSentOnceClosed() {
        val input = Input(recording(), {})
        input.close()
        assertFalse(input.give(Event.Key(KEY_A, true, 0)))
        input.start()
        go.countDown()
        assertTrue(sent.isEmpty())
    }

    private companion object {
        const val WAIT_S = 5L
        const val FULL = 2
        const val MARK = 0x7f
        const val KEY_A: Short = 0x41
        const val KEY_B: Short = 0x42
    }
}
