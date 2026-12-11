package dev.wianger.collie.feature.session

import org.junit.Assert.assertEquals
import org.junit.Test

class DiffTest {
    private val patch = (1..100).joinToString("\n") { "+line $it" } + "\n"

    @Test
    fun aLongPatchShowsItsHeadAndCountsTheRest() {
        val (lines, hidden) = diffShown(patch, whole = false)
        assertEquals(40, lines.size)
        assertEquals("+line 40", lines.last())
        assertEquals(60, hidden)
    }

    @Test
    fun openedItShowsEverythingAndAShortOneIsWhole() {
        assertEquals(100 to 0, diffShown(patch, whole = true).let { it.first.size to it.second })
        assertEquals(listOf("-a", "+b") to 0, diffShown("-a\n+b\n", whole = false))
    }
}
