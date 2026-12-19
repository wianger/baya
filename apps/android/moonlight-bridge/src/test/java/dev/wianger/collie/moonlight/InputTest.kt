package dev.wianger.collie.moonlight

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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
        assertTrue("the input was sent", input.awaitIdle(WAIT_S * 1_000))
    }

    @Test
    fun positionsMergeButTheLastBeforeAPressGoes() {
        val input = Input(recording(), {})
        input.give(Event.Scroll(Event.Axis.HORIZONTAL, 1))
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
                Event.Scroll(Event.Axis.HORIZONTAL, 1),
                Event.Position(2, 2, 10, 10),
                Event.Button(Mouse.LEFT, true),
                Event.Position(4, 4, 10, 10),
            ),
            sent,
        )
        input.halt()
    }

    @Test
    fun wheelTurnsAddUpAndAFingersMovesMerge() {
        val input = Input(recording(), {})
        input.give(Event.Touch(Touch.DOWN, 2, 0.3f, 0f, 0f, 0f, 0f))
        input.start()
        input.give(Event.Scroll(Event.Axis.VERTICAL, 120))
        input.give(Event.Scroll(Event.Axis.VERTICAL, -40))
        input.give(Event.Scroll(Event.Axis.HORIZONTAL, 120))
        input.give(Event.Touch(Touch.MOVE, 1, 0.1f, 0f, 0f, 0f, 0f))
        input.give(Event.Touch(Touch.MOVE, 1, 0.2f, 0f, 0f, 0f, 0f))
        input.give(Event.Touch(Touch.MOVE, 2, 0.3f, 0f, 0f, 0f, 0f))
        input.give(Event.Touch(Touch.UP, 2, 0.3f, 0f, 0f, 0f, 0f))
        go.countDown()
        drained(input)
        assertEquals(
            listOf(
                Event.Touch(Touch.DOWN, 2, 0.3f, 0f, 0f, 0f, 0f),
                Event.Scroll(Event.Axis.VERTICAL, 80),
                Event.Scroll(Event.Axis.HORIZONTAL, 120),
                Event.Touch(Touch.MOVE, 1, 0.2f, 0f, 0f, 0f, 0f),
                Event.Touch(Touch.MOVE, 2, 0.3f, 0f, 0f, 0f, 0f),
                Event.Touch(Touch.UP, 2, 0.3f, 0f, 0f, 0f, 0f),
            ),
            sent,
        )
        input.halt()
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
        input.halt()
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
        input.give(Event.Key(KEY_A, true, 0))
        assertTrue(ended.await(WAIT_S, TimeUnit.SECONDS))
        assertEquals("input is not reaching the host", why)
        input.halt()
    }

    @Test
    fun aFullQueueRefusesPressesAndKeepsReleases() {
        // A press holds 64 (itself and its release's room), the text 62.
        val input = Input(recording(), {}, bound = 140)
        input.give(Event.Key(KEY_A, true, 0))
        assertNull(input.give(Event.Text(ByteArray(30))))
        assertEquals("past the bound", Refused.BACKED_UP, input.give(Event.Key(KEY_B, true, 0)))
        assertNull("a release is always kept", input.give(Event.Key(KEY_A, false, 0)))
        input.start()
        go.countDown()
        drained(input)
        assertEquals(
            listOf(Event.Key(KEY_A, true, 0), Event.Text::class, Event.Key(KEY_A, false, 0)),
            sent.map {
                if (it is Event.Text) Event.Text::class else it
            },
        )
        input.halt()
    }

    @Test
    fun nothingIsSentOnceClosed() {
        val input = Input(recording(), {})
        input.halt()
        assertEquals(Refused.BACKED_UP, input.give(Event.Key(KEY_A, true, 0)))
        input.start()
        go.countDown()
        assertTrue(sent.isEmpty())
    }

    @Test
    fun aPasteIsTakenWholeOrNotAtAll() {
        val input = Input(recording(), {}, bound = 200)
        val enter = listOf(Event.Key(KEY_ENTER, true, 0), Event.Key(KEY_ENTER, false, 0))
        val line = { n: Int -> Event.Text(ByteArray(n)) }
        // More than the queue ever holds.
        assertEquals(Refused.TOO_LONG, input.giveAll(listOf(line(100)) + enter + listOf(line(100))))
        assertNull(input.give(line(100)))
        // Room for some of it, not all: none of it.
        assertEquals(Refused.BACKED_UP, input.giveAll(listOf(line(10)) + enter + listOf(line(10))))
        input.start()
        go.countDown()
        drained(input)
        assertEquals("only the line given alone went", 1, sent.size)
        input.halt()
    }

    @Test
    fun whatTheCoreCannotTakeEndsTheStreamAtOnce() {
        val ended = CountDownLatch(1)
        var why = ""
        var tries = 0
        val input =
            Input({
                tries++
                ALLOCATION
            }, {
                why = it
                ended.countDown()
            }, stuck = 60_000, retry = 1)
        input.start()
        input.give(Event.Key(KEY_A, true, 0))
        assertTrue(ended.await(WAIT_S, TimeUnit.SECONDS))
        assertEquals("the phone ran out of memory sending input", why)
        assertEquals("never tried again", 1, tries)
        input.halt()
    }

    @Test
    fun inputTheHostDoesNotTakeAndAStreamGoingDownAreNoFailures() {
        val notes = Collections.synchronizedList(mutableListOf<String>())
        var failed = false
        val input =
            Input(
                recording { event ->
                    when {
                        event is Event.Touch -> UNSUPPORTED
                        event is Event.Key && event.code == KEY_B -> Input.STOPPING
                        else -> 0
                    }
                },
                { failed = true },
                note = { notes.add(it) },
            )
        input.start()
        go.countDown()
        repeat(2) { input.give(Event.Touch(Touch.DOWN, it, 0f, 0f, 0f, 0f, 0f)) }
        input.give(Event.Key(KEY_B, true, 0))
        input.give(Event.Key(KEY_A, true, 0))
        drained(input)
        assertFalse(failed)
        assertEquals("said once", 1, notes.size)
        assertEquals(listOf(Event.Key(KEY_A, true, 0)), sent)
        input.halt()
    }

    @Test
    fun aWheelWhoseTurnWaitsIsSentAgainAloneAndBothWheelsMerge() {
        var fullOnce = 2
        val tried = Collections.synchronizedList(mutableListOf<Event.Axis>())
        val input =
            Input(
                recording { event ->
                    if (event is Event.Scroll) tried.add(event.axis)
                    if (event is Event.Scroll && event.axis == Event.Axis.HORIZONTAL && fullOnce-- > 0) FULL else 0
                },
                {},
                retry = 1,
            )
        val both = { v: Int, h: Int ->
            listOf(Event.Scroll(Event.Axis.VERTICAL, v), Event.Scroll(Event.Axis.HORIZONTAL, h))
        }
        input.give(Event.Touch(Touch.DOWN, 1, 0f, 0f, 0f, 0f, 0f))
        assertNull(input.giveAll(both(120, 60)))
        assertNull(input.giveAll(both(-20, 60)))
        input.start()
        go.countDown()
        drained(input)
        assertEquals(
            listOf(
                Event.Touch(Touch.DOWN, 1, 0f, 0f, 0f, 0f, 0f),
                Event.Scroll(Event.Axis.VERTICAL, 100),
                Event.Scroll(Event.Axis.HORIZONTAL, 120),
            ),
            sent,
        )
        assertEquals(
            "the vertical turn went once",
            listOf(Event.Axis.VERTICAL, Event.Axis.HORIZONTAL, Event.Axis.HORIZONTAL, Event.Axis.HORIZONTAL),
            tried,
        )
        input.halt()
    }

    @Test
    fun movesThatCannotMergeStillWaitWithinTheBound() {
        val input = Input(recording(), {}, bound = 100)
        val refused =
            (0 until 10).map {
                if (it % 2 == 0) {
                    input.give(Event.Position(it.toShort(), 0, 10, 10))
                } else {
                    input.give(Event.Scroll(Event.Axis.VERTICAL, 120))
                }
            }
        // Three of 32 bytes fit in 100; then every scroll is refused, and a
        // position only replaces the one waiting last.
        assertEquals(
            listOf<Refused?>(null, null, null) + List(7) { if (it % 2 == 0) Refused.BACKED_UP else null },
            refused,
        )
        input.halt()
    }

    @Test
    fun haltingNeverWaitsForASendUnderWay() {
        val sending = CountDownLatch(1)
        val input =
            Input({
                sending.countDown()
                go.await(WAIT_S, TimeUnit.SECONDS)
                0
            }, {})
        input.start()
        input.give(Event.Key(KEY_A, true, 0))
        assertTrue(sending.await(WAIT_S, TimeUnit.SECONDS))
        val since = System.nanoTime()
        input.halt()
        assertFalse("the sender is still in its send", input.join(20))
        assertTrue(TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - since) < 1_000)
        go.countDown()
        assertTrue(input.join(WAIT_S * 1_000))
    }

    @Test
    fun aPressKeepsRoomForItsRelease() {
        // Two presses fill it: each holds itself and its release's room.
        val input = Input(recording(), {}, bound = 128)
        assertNull(input.give(Event.Key(KEY_A, true, 0)))
        assertNull(input.give(Event.Button(Mouse.LEFT, true)))
        assertEquals(Refused.BACKED_UP, input.give(Event.Key(KEY_B, true, 0)))
        assertEquals("a move needs room too", Refused.BACKED_UP, input.give(Event.Position(1, 1, 10, 10)))
        assertNull("releases take the room kept", input.give(Event.Key(KEY_A, false, 0)))
        assertNull(input.give(Event.Button(Mouse.LEFT, false)))
        input.start()
        go.countDown()
        drained(input)
        assertEquals(4, sent.size)
        // All sent: the room is free again.
        assertNull(input.give(Event.Key(KEY_B, true, 0)))
        assertNull(input.give(Event.Key(KEY_A, true, 0)))
        input.halt()
    }

    @Test
    fun typingCostsWhatTheQueueHoldsOfIt() {
        for (text in listOf("", "a", "\n", "line\n\nnext", "中文，好\n😀 e\u0301\n", "\n\nend")) {
            val events = mutableListOf<Event>()
            text.split('\n').forEachIndexed { i, line ->
                if (i > 0) {
                    events += Event.Key(KEY_ENTER, true, 0)
                    events += Event.Key(KEY_ENTER, false, 0)
                }
                if (line.isNotEmpty()) events += Event.Text(line.toByteArray())
            }
            assertEquals(text, Input.plan(events, emptySet()).adds, Input.typingCost(text))
        }
        // 2,048 new lines: their presses and releases' room are twice the bound.
        assertEquals(2L * Input.BOUND_BYTES, Input.typingCost("\n".repeat(2048)))
    }

    @Test
    fun aCoreDownUnderAStreamStillUpEndsIt() {
        val ended = CountDownLatch(1)
        var why = ""
        val input =
            Input({ Input.NOT_UP }, {
                why = it
                ended.countDown()
            })
        input.start()
        input.give(Event.Key(KEY_A, true, 0))
        assertTrue(ended.await(WAIT_S, TimeUnit.SECONDS))
        assertEquals("the stream's core is no longer up", why)
        input.halt()
    }

    @Test
    fun joiningWaitsItsWholeTimeWhateverInterruptsIt() {
        val input = Input(recording(), {})
        input.start()
        input.give(Event.Key(KEY_A, true, 0))
        val from = System.nanoTime()
        Thread.currentThread().interrupt()
        assertFalse("the sender is held", input.join(JOIN_MS))
        val waited = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - from)
        assertTrue("interrupted, it was given back", Thread.interrupted())
        assertTrue("waited $waited ms", waited >= JOIN_MS - 5)
        go.countDown()
        input.halt()
        assertTrue(input.join(WAIT_S * 1000))
    }

    @Test
    fun aClickWhereThePointerIsLeavesNoRoomBehind() {
        for (bound in listOf(256, 128)) {
            val input = Input(recording(), {}, bound = bound)
            input.start()
            go.countDown()
            repeat(10) {
                assertNull(
                    "click $it at $bound",
                    input.giveAll(listOf(Event.Position(1, 1, 10, 10), Event.Button(Mouse.LEFT, true))),
                )
                assertNull(input.give(Event.Button(Mouse.LEFT, false)))
                drained(input)
            }
            assertEquals(20, sent.count { it is Event.Button })
            assertEquals(
                "one down, one up, each click",
                List(10) { listOf(true, false) }.flatten(),
                sent.filterIsInstance<Event.Button>().map { it.down },
            )
            // All of it free again: a press and a move with its own.
            assertNull(input.giveAll(listOf(Event.Position(1, 1, 10, 10), Event.Button(Mouse.LEFT, true))))
            assertNull(input.give(Event.Text(ByteArray(bound - 96 - 32))))
            input.halt()
            sent.clear()
        }
    }

    @Test
    fun aKeyHeldKeepsOneReleasesRoomAndCancelledFingersKeepNone() {
        val input = Input(recording(), {}, bound = 256)
        input.start()
        go.countDown()
        // A key pressed four times as it is held (its repeats), let go once.
        repeat(4) { assertNull(input.give(Event.Key(KEY_A, true, 0))) }
        assertNull(input.give(Event.Key(KEY_A, false, 0)))
        drained(input)
        // Three fingers down and called off, three times.
        repeat(3) {
            for (finger in 0 until 3) assertNull(input.give(Event.Touch(Touch.DOWN, finger, 0f, 0f, 0f, 0f, 0f)))
            assertNull(input.give(Event.CancelTouches))
            drained(input)
        }
        assertNull("nothing held: all of it is free", input.give(Event.Text(ByteArray(256 - 32))))
        drained(input)
        sent.clear()
        // What is not held says nothing to the host.
        assertNull(input.give(Event.Key(KEY_B, false, 0)))
        assertNull(input.give(Event.CancelTouches))
        assertNull(input.give(Event.Touch(Touch.UP, 7, 0f, 0f, 0f, 0f, 0f)))
        drained(input)
        assertEquals(emptyList<Event>(), sent)
        input.halt()
    }

    @Test
    fun aPasteWhileEnterIsHeldNeverLetsItGo() {
        val input = Input(recording(), {}, bound = 256)
        input.start()
        go.countDown()
        assertNull(input.give(Event.Key(KEY_ENTER, true, 0)))
        val line = Event.Text("a".toByteArray())
        assertNull(input.giveAll(listOf(line, Event.Key(KEY_ENTER, true, 0), Event.Key(KEY_ENTER, false, 0))))
        drained(input)
        assertEquals(
            "the paste's Enter is the held key pressed again",
            listOf(Event.Key(KEY_ENTER, true, 0), line, Event.Key(KEY_ENTER, true, 0)),
            sent,
        )
        // The hand lets go: that release goes, and frees the room.
        assertNull(input.give(Event.Key(KEY_ENTER, false, 0)))
        drained(input)
        assertEquals(Event.Key(KEY_ENTER, false, 0), sent.last())
        assertNull(input.give(Event.Text(ByteArray(256 - 32))))
        input.halt()
    }

    private companion object {
        const val WAIT_S = 5L
        const val JOIN_MS = 200L
        const val FULL = 2
        const val KEY_A: Short = 0x41
        const val KEY_B: Short = 0x42
        const val KEY_ENTER: Short = 0x0d
        const val ALLOCATION = -1
        const val UNSUPPORTED = -5501
    }
}
