package dev.wianger.collie.feature.screen

import org.junit.Assert.assertEquals
import org.junit.Test

/** A click presses once, whether or not the phone shows the pointer. */
class PressTest {
    @Test
    fun aPressTakenWhereThePointerIsIsNotPressedAgain() {
        val pressed = mutableListOf<String>()
        val refused: String? =
            pressOnce(
                Point(3f, 4f),
                at = {
                    pressed += "at ${it.x},${it.y}"
                    null
                },
                plain = {
                    pressed += "plain"
                    null
                },
            )
        assertEquals(null, refused)
        assertEquals(listOf("at 3.0,4.0"), pressed)
    }

    @Test
    fun withNoPointerShownThePressIsPlain() {
        val pressed = mutableListOf<String>()
        val refused =
            pressOnce<String?>(null, at = {
                pressed += "at"
                null
            }, plain = {
                pressed += "plain"
                "backed up"
            })
        assertEquals("backed up", refused)
        assertEquals(listOf("plain"), pressed)
    }
}
