package dev.wianger.collie.feature.screen

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ViewportTest {
    // A 2400x1080 view showing a 16:9 picture fitted: 1920x1080 at x 240.
    private val view =
        Viewport().apply { layout(2400f, 1080f, 240f, 0f, 1920f, 1080f) }

    private fun assertNear(
        expected: Point,
        actual: Point,
    ) {
        assertEquals(expected.x, actual.x, 0.01f)
        assertEquals(expected.y, actual.y, 0.01f)
    }

    @Test
    fun unzoomedThePictureIsFittedAndPointsMapBothWays() {
        assertFalse(view.zoomed)
        assertNear(Point(240f, 0f), view.toView(0f, 0f))
        assertNear(Point(0.5f, 0.5f), view.toStream(1200f, 540f))
        // In the bars: the nearest edge.
        assertNear(Point(0f, 0.5f), view.toStream(100f, 540f))
    }

    @Test
    fun thePointUnderThePinchStaysThere() {
        val under = view.toStream(1000f, 400f)
        view.zoom(2f, 1000f, 400f)
        assertTrue(view.zoomed)
        assertNear(Point(1000f, 400f), view.toView(under.x, under.y))
    }

    @Test
    fun aZoomedPictureCoversTheViewAndASmallOneIsCentred() {
        // Zoomed at the top left corner: the picture's corner stays at the view's.
        view.zoom(2f, 0f, 0f)
        assertNear(Point(0f, 0f), view.toView(0f, 0f))
        view.pan(-1e6f, -1e6f)
        assertNear(Point(2400f, 1080f), view.toView(1f, 1f))
        // Slightly zoomed, narrower than the view: centred across.
        view.reset()
        view.zoom(1.1f, 1200f, 540f)
        val left = view.toView(0f, 0f).x
        assertEquals(2400f - view.toView(1f, 0f).x, left, 0.01f)
    }

    @Test
    fun zoomStaysBetweenOneAndFour() {
        view.zoom(10f, 1200f, 540f)
        assertEquals(4f, view.scale)
        view.zoom(0.01f, 1200f, 540f)
        assertEquals(1f, view.scale)
        assertFalse(view.zoomed)
    }

    @Test
    fun theFollowedPointerIsKeptOutOfTheOuterBand() {
        view.zoom(3f, 1200f, 540f)
        // Inside the middle: nothing moves.
        val before = view.dx
        view.follow(0.5f, 0.5f)
        assertEquals(before, view.dx)
        // Near the right edge of the picture: the view shifts to keep it 18% in.
        view.follow(0.9f, 0.5f)
        assertEquals(2400f * 0.82f, view.toView(0.9f, 0.5f).x, 0.5f)
        // At the very edge the picture's edge stops at the view's.
        view.follow(1f, 0.5f)
        assertNear(Point(2400f, view.toView(1f, 0.5f).y), view.toView(1f, 0.5f))
    }

    @Test
    fun unzoomedNothingFollows() {
        view.follow(1f, 1f)
        assertEquals(0f, view.dx)
    }
}
