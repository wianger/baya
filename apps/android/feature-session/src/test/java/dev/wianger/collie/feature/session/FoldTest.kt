package dev.wianger.collie.feature.session

import dev.wianger.collie.core.Block
import dev.wianger.collie.core.ChoiceKind
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.Role
import dev.wianger.collie.core.TimelineRow
import org.junit.Assert.assertEquals
import org.junit.Test

class FoldTest {
    private fun tool(
        title: String,
        status: String = "completed",
    ) = Entry.ToolCall(title, "read", status, null, emptyList(), emptyList())

    private fun said(text: String) = Entry.Message(Role.Agent, null, listOf(Block.Text(text)))

    private fun rows(vararg entries: Entry) = entries.mapIndexed { i, entry -> TimelineRow("r$i", entry) }

    @Test
    fun finishedToolCallsInARowFoldIntoOneRun() {
        val shown = fold(rows(said("look"), tool("a"), tool("b", "failed"), said("done")), asking = false)
        assertEquals(listOf("r0", "run:r1", "r3"), shown.map { it.key })
        assertEquals(listOf("a", "b"), (shown[1] as Shown.Run).calls.map { it.title })
    }

    @Test
    fun aRunningCallEndsTheRunAndStandsAlone() {
        val shown = fold(rows(tool("a"), tool("b", "in_progress"), tool("c")), asking = false)
        assertEquals(listOf("run:r0", "r1", "run:r2"), shown.map { it.key })
    }

    @Test
    fun aRunKeepsItsKeyAsItGrows() {
        val before = fold(rows(tool("a"), tool("b", "in_progress")), asking = false)
        val after = fold(rows(tool("a"), tool("b")), asking = false)
        assertEquals("run:r0", before.first().key)
        assertEquals(listOf("run:r0"), after.map { it.key })
    }

    @Test
    fun aDecisionCarriesTheQuestionItSettles() {
        val decided = Entry.Decided("Allow once", ChoiceKind.AllowOnce, null)
        val shown = fold(rows(Entry.Asked("Run git push", null), tool("a"), decided), asking = false)
        assertEquals(listOf("run:r1", "r2"), shown.map { it.key })
        assertEquals("Run git push", (shown[1] as Shown.Settled).asked?.title)
    }

    @Test
    fun anOpenQuestionStaysAtTheComposerWhileItIsAsked() {
        val asked = rows(said("hm"), Entry.Asked("Run git push", null))
        assertEquals(listOf("r0"), fold(asked, asking = true).map { it.key })
        assertEquals(listOf("r0", "r1"), fold(asked, asking = false).map { it.key })
    }
}
