package dev.wianger.collie.feature.screen

import dev.wianger.collie.feature.screen.PadAction.Move
import dev.wianger.collie.feature.screen.PadAction.Press
import dev.wianger.collie.feature.screen.PadAction.Release
import dev.wianger.collie.feature.screen.PadAction.Scroll
import dev.wianger.collie.feature.screen.PadAction.Zoom
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class TrackpadTest {
    // 1 px per dp, 8 px of slop, the stream as large as the screen.
    private val pad = Trackpad(density = 1f, slop = 8f)

    private fun one(
        x: Float,
        y: Float,
    ) = mapOf(0 to Point(x, y))

    private fun moves(actions: List<PadAction>) = actions.filterIsInstance<Move>()

    @Test
    fun aTapClicksAndAWobbleIsStillATap() {
        assertEquals(emptyList<PadAction>(), pad.down(0, 100f, 100f, 0))
        assertEquals(emptyList<PadAction>(), pad.move(one(104f, 103f), 40))
        assertEquals(listOf(Press(Button.Left), Release(Button.Left)), pad.up(0, 104f, 103f, 90))
    }

    @Test
    fun aRestedFingerIsNoTap() {
        pad.down(0, 100f, 100f, 0)
        assertEquals(emptyList<PadAction>(), pad.up(0, 100f, 100f, 600))
    }

    @Test
    fun slowAimingIsNeverRoundedAway() {
        pad.down(0, 0f, 0f, 0)
        pad.move(one(10f, 0f), 100) // past the slop
        val all = mutableListOf<PadAction>()
        var x = 10f
        repeat(40) { i ->
            x += 0.25f
            all += pad.move(one(x, 0f), 200L + i * 100)
        }
        // 10 px at a crawl: 1:1, whole.
        assertEquals(10, moves(all).sumOf { it.dx })
    }

    @Test
    fun aFastFlickGoesFurtherThanTheSameDistanceSlowly() {
        pad.down(0, 0f, 0f, 0)
        pad.move(one(9f, 0f), 1)
        val fast = moves(pad.move(one(209f, 0f), 50)).sumOf { it.dx }
        pad.up(0, 209f, 0f, 60)
        pad.down(0, 0f, 0f, 1000)
        pad.move(one(9f, 0f), 1001)
        val slow = moves(pad.move(one(209f, 0f), 2001)).sumOf { it.dx }
        assertTrue("fast $fast, slow $slow", fast > slow)
        assertTrue(fast <= 200 * 2.5)
    }

    @Test
    fun theStreamScaleApplies() {
        pad.scale = 2f
        pad.down(0, 0f, 0f, 0)
        pad.move(one(10f, 0f), 1000)
        assertEquals(listOf(Move(20, 0)), pad.move(one(20f, 0f), 2000))
    }

    @Test
    fun twoFingersTappedClickRight() {
        pad.down(0, 100f, 100f, 0)
        pad.pointerDown(1, 150f, 100f)
        assertEquals(listOf(Press(Button.Right), Release(Button.Right)), pad.pointerUp(1, 80))
        // The last finger up does nothing more.
        assertEquals(emptyList<PadAction>(), pad.up(0, 100f, 100f, 100))
    }

    @Test
    fun twoFingersDraggedScrollAsThePhoneDoes() {
        pad.down(0, 100f, 300f, 0)
        pad.pointerDown(1, 150f, 300f)
        val up = pad.move(mapOf(0 to Point(100f, 240f), 1 to Point(150f, 240f)), 100)
        // Fingers up 60 dp: the wheel down two notches.
        assertEquals(listOf(Scroll(-240, 0)), up)
        val left = pad.move(mapOf(0 to Point(70f, 240f), 1 to Point(120f, 240f)), 200)
        assertEquals(listOf(Scroll(0, 120)), left)
        assertEquals(emptyList<PadAction>(), pad.pointerUp(1, 300))
        assertEquals(emptyList<PadAction>(), pad.move(one(0f, 0f), 310))
    }

    @Test
    fun aTapThenAHeldFingerDrags() {
        pad.down(0, 100f, 100f, 0)
        pad.up(0, 100f, 100f, 50)
        assertEquals(listOf(Press(Button.Left)), pad.down(0, 102f, 101f, 200))
        pad.move(one(140f, 101f), 400)
        val moved = moves(pad.move(one(180f, 101f), 600))
        assertTrue(moved.isNotEmpty())
        assertEquals(listOf(Release(Button.Left)), pad.up(0, 180f, 101f, 700))
    }

    @Test
    fun aTapLongAfterAnotherDoesNotDrag() {
        pad.down(0, 100f, 100f, 0)
        pad.up(0, 100f, 100f, 50)
        assertEquals(emptyList<PadAction>(), pad.down(0, 100f, 100f, 1000))
    }

    @Test
    fun cancelledWhileDraggingLetsGo() {
        pad.down(0, 100f, 100f, 0)
        pad.up(0, 100f, 100f, 50)
        pad.down(0, 100f, 100f, 100)
        assertEquals(listOf(Release(Button.Left)), pad.cancel())
        assertEquals(emptyList<PadAction>(), pad.cancel())
    }

    @Test
    fun twoFingersSpreadZoomAboutThemAndScrollNothing() {
        pad.down(0, 100f, 300f, 0)
        pad.pointerDown(1, 200f, 300f)
        // Apart by 40 px more, the middle still: a zoom, 140 / 100.
        val spread = pad.move(mapOf(0 to Point(80f, 300f), 1 to Point(220f, 300f)), 50)
        assertEquals(listOf(Zoom(1.4f, Point(150f, 300f), 0f, 0f)), spread)
        // Then moved together: still the zoom, now shifting too.
        val moved = pad.move(mapOf(0 to Point(80f, 280f), 1 to Point(220f, 280f)), 100)
        assertEquals(listOf(Zoom(1f, Point(150f, 280f), 0f, -20f)), moved)
        // Lifting after a zoom clicks nothing.
        assertEquals(emptyList<PadAction>(), pad.pointerUp(1, 120))
        assertEquals(emptyList<PadAction>(), pad.up(0, 80f, 280f, 130))
    }

    @Test
    fun twoFingersTravellingTogetherStillScroll() {
        pad.down(0, 100f, 300f, 0)
        pad.pointerDown(1, 150f, 300f)
        val actions = pad.move(mapOf(0 to Point(100f, 270f), 1 to Point(152f, 270f)), 100)
        assertTrue(actions.all { it is Scroll })
        assertTrue(actions.isNotEmpty())
    }
}
