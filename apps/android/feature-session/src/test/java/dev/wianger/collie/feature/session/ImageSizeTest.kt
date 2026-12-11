package dev.wianger.collie.feature.session

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ImageSizeTest {
    @Test
    fun aLargeImageShrinksToTheLimitKeepingItsShape() {
        assertEquals(2048 to 1536, fitWithin(4000, 3000, 2048))
        assertEquals(720 to 2048, fitWithin(1125, 3200, 2048))
    }

    @Test
    fun anImageThatFitsIsLeftAlone() {
        assertNull(fitWithin(2048, 100, 2048))
        assertNull(fitWithin(10, 10, 2048))
        // Before the window is measured there is no limit to fit.
        assertNull(fitWithin(4000, 3000, 0))
    }

    @Test
    fun aSliverKeepsAPixel() {
        assertEquals(2048 to 1, fitWithin(100_000, 3, 2048))
    }
}
