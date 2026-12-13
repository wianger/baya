package dev.wianger.collie.feature.session

import dev.wianger.collie.ui.CodeKind
import dev.wianger.collie.ui.CodeRun
import org.junit.Assert.assertEquals
import org.junit.Test

class LinesTest {
    private fun all(text: String) = Lines(text).let { lines -> List(lines.count) { lines[it] } }

    @Test
    fun lines_leave_their_ends_out() {
        assertEquals(listOf("a", "b"), all("a\nb\n"))
        assertEquals(listOf("a", "b"), all("a\r\nb"))
        assertEquals(listOf("a", "", "c"), all("a\n\nc"))
        assertEquals(listOf(""), all(""))
        assertEquals(listOf("", ""), all("\n\n"))
    }

    @Test
    fun runs_are_cut_to_their_lines() {
        val lines = Lines("let s = \"a\nb\";\nx")
        // A string from the quote on line 0 to the one on line 1.
        val runs = runsByLine(lines, listOf(CodeRun(0, 3, CodeKind.Keyword), CodeRun(8, 13, CodeKind.String)))
        assertEquals(listOf(CodeRun(0, 3, CodeKind.Keyword), CodeRun(8, 10, CodeKind.String)), runs[0])
        assertEquals(listOf(CodeRun(0, 2, CodeKind.String)), runs[1])
        assertEquals(emptyList<CodeRun>(), runs[2])
    }

    @Test
    fun a_search_finds_every_place_ignoring_case() {
        val lines = Lines("Foo foo\nbar\nFOO")
        assertEquals(listOf(Found(0, 0, 3), Found(0, 4, 7), Found(2, 0, 3)), find(lines, "foo"))
        assertEquals(emptyList<Found>(), find(lines, ""))
    }

    @Test
    fun wide_characters_take_two_cells() {
        assertEquals(6, cells("中文ab"))
        assertEquals(5, cells("\ta"))
        assertEquals(4, widest(Lines("ab\n中文\nabc")))
    }
}
