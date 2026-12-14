package dev.wianger.collie.feature.session

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SlicesTest {
    @Test
    fun aLongLineIsCutIntoPiecesThatAddUpToIt() {
        val line = "a".repeat(1000) + "中".repeat(10) + "😀".repeat(300)
        val slices = Slices(line)
        assertEquals(line.length, slices.chars.last())
        assertEquals(cells(line), slices.cells.last())
        // No piece starts inside a character.
        for (start in slices.chars.dropLast(1)) assertTrue(!Character.isLowSurrogate(line[start]))
        assertEquals(0, slices.at(0f))
        assertEquals(1, slices.at(CHUNK.toFloat()))
        assertEquals(slices.count - 1, slices.at(1e9f))
    }

    @Test
    fun aShortOrEmptyLineIsOnePiece() {
        assertEquals(1, Slices("short").count)
        assertEquals(1, Slices("").count)
        assertEquals(0, Slices("").at(5f))
    }
}
