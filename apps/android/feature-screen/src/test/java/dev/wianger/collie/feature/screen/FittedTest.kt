package dev.wianger.collie.feature.screen

import org.junit.Assert.assertEquals
import org.junit.Test

class FittedTest {
    // A 2400x1080 panel held sideways, the camera taking 120 px of one end.
    private val left = Edges(120, 0, 0, 0)
    private val right = Edges(0, 0, 120, 0)

    @Test
    fun a_picture_the_letterbox_already_clears_stays_centred() {
        // 16:9 fills 1920 of 2400: 240 a side, more than the cutout.
        assertEquals(Frame(240, 0, 1920, 1080), fitted(2400, 1080, 1920, 1080, left))
        assertEquals(Frame(240, 0, 1920, 1080), fitted(2400, 1080, 1920, 1080, right))
        assertEquals(Frame(240, 0, 1920, 1080), fitted(2400, 1080, 1920, 1080, Edges.NONE))
    }

    @Test
    fun a_wider_picture_moves_only_as_far_as_it_must() {
        // 2560 wide shrinks to the 2280 left (by 57/64), against the cutout.
        assertEquals(Frame(120, 59, 2280, 961), fitted(2400, 1080, 2560, 1080, left))
        assertEquals(Frame(0, 59, 2280, 961), fitted(2400, 1080, 2560, 1080, right))
    }

    @Test
    fun a_picture_nearly_as_wide_shifts_without_shrinking() {
        // 2200 wide: centred, 100 a side, short of the 120 by 20.
        assertEquals(Frame(120, 0, 2200, 1080), fitted(2400, 1080, 2200, 1080, left))
        assertEquals(Frame(80, 0, 2200, 1080), fitted(2400, 1080, 2200, 1080, right))
    }
}
