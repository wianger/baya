package dev.wianger.collie.feature.session

import dev.wianger.collie.core.Block
import dev.wianger.collie.core.ChoiceKind
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.Role
import dev.wianger.collie.core.TimelineRow
import dev.wianger.collie.core.ToolOutput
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
        val shown = fold(rows(said("look"), tool("a"), tool("b", "failed"), said("done")), asking = 0)
        assertEquals(listOf("r0", "run:r1", "r3"), shown.map { it.key })
        assertEquals(listOf("a", "b"), (shown[1] as Shown.Run).calls.map { it.title })
    }

    @Test
    fun aRunningCallEndsTheRunAndStandsAlone() {
        val shown = fold(rows(tool("a"), tool("b", "in_progress"), tool("c")), asking = 0)
        assertEquals(listOf("run:r0", "r1", "run:r2"), shown.map { it.key })
    }

    @Test
    fun aRunKeepsItsKeyAsItGrows() {
        val before = fold(rows(tool("a"), tool("b", "in_progress")), asking = 0)
        val after = fold(rows(tool("a"), tool("b")), asking = 0)
        assertEquals("run:r0", before.first().key)
        assertEquals(listOf("run:r0"), after.map { it.key })
    }

    @Test
    fun aDecisionCarriesTheQuestionItSettles() {
        val decided = Entry.Decided("Allow once", ChoiceKind.AllowOnce, null)
        val shown = fold(rows(Entry.Asked("Run git push", null), tool("a"), decided), asking = 0)
        assertEquals(listOf("run:r1", "r2"), shown.map { it.key })
        assertEquals("Run git push", (shown[1] as Shown.Settled).asked?.title)
    }

    @Test
    fun decisionsAnswerQuestionsInTheOrderTheyWereAsked() {
        val allowed = Entry.Decided("Allow once", ChoiceKind.AllowOnce, null)
        val shown = fold(rows(Entry.Asked("first", null), Entry.Asked("second", null), allowed), asking = 1)
        assertEquals(listOf("r2"), shown.map { it.key })
        assertEquals("first", (shown.single() as Shown.Settled).asked?.title)
    }

    @Test
    fun onlyTheLatestOpenQuestionsGiveWayToTheComposer() {
        val shown = fold(rows(Entry.Asked("orphan", null), said("hm"), Entry.Asked("live", null)), asking = 1)
        assertEquals(listOf("r0", "r1"), shown.map { it.key })
    }

    @Test
    fun theCallThatJustFinishedStaysOpenWhileTheTurnRuns() {
        val shown = fold(rows(tool("a"), tool("b")), asking = 0, running = true)
        assertEquals(listOf("run:r0", "r1"), shown.map { it.key })
        val followed = fold(rows(tool("a"), tool("b"), said("x")), asking = 0, running = true)
        assertEquals(listOf("run:r0", "r2"), followed.map { it.key })
    }

    @Test
    fun aCancelledCallIsOver() {
        assertEquals(listOf("run:r0"), fold(rows(tool("a", "cancelled")), asking = 0).map { it.key })
    }

    @Test
    fun anOpenQuestionStaysAtTheComposerWhileItIsAsked() {
        val asked = rows(said("hm"), Entry.Asked("Run git push", null))
        assertEquals(listOf("r0"), fold(asked, asking = 1).map { it.key })
        assertEquals(listOf("r0", "r1"), fold(asked, asking = 0).map { it.key })
    }

    private fun asked(text: String) = Entry.Message(Role.User, null, listOf(Block.Text(text)))

    private fun edit(
        vararg files: String,
        patch: String? = null,
    ) = Entry.ToolCall("edit", "edit", "completed", null, emptyList(), listOf(ToolOutput.Diff(files.toList(), patch)))

    private fun ended(
        at: Long,
        elapsedMs: Long? = 1_000,
    ) = Entry.TurnEnd(at, elapsedMs)

    @Test
    fun aTurnsEditsAndTimeGoOnItsLastReplyOncePerFile() {
        val timeline =
            rows(
                asked("fix it"),
                said("looking"),
                edit("M a.rs", patch = "--- a\n+++ b\n+one\n+two\n-three"),
                edit("M a.rs", "A b.rs", patch = "+four"),
                said("done"),
                ended(at = 10),
                asked("thanks"),
                said("welcome"),
                ended(at = 20, elapsedMs = null),
            )
        val shown = fold(timeline, asking = 0)
        // The turn's end draws nothing.
        assertEquals(listOf("r0", "r1", "run:r2", "r4", "r6", "r7"), shown.map { it.key })
        val byKey = shown.filterIsInstance<Shown.Single>().associate { it.key to it.turn }
        assertEquals(TurnSummary(10, 1_000, Edits(files = 2, added = 3, removed = 1)), byKey["r4"])
        assertEquals(null, byKey["r1"])
        // A turn that edited nothing still says when it ended.
        assertEquals(TurnSummary(20, null, null), byKey["r7"])
    }

    @Test
    fun aTurnStillRunningHasNoSummaryYet() {
        val timeline = rows(asked("go"), edit("M a.rs", patch = "+x"), said("so far"))
        assertEquals(emptyMap<String, TurnSummary>(), turns(timeline))
        assertEquals(TurnSummary(5, 1_000, Edits(1, 1, 0)), turns(timeline + TimelineRow("end", ended(5)))["r2"])
    }

    @Test
    fun aTurnIsClosedByItsEndNotByThePromptsInIt() {
        // A prompt steered into a running turn belongs to that turn.
        val timeline = rows(asked("go"), said("first"), asked("also this"), said("both done"), ended(7))
        val byKey = turns(timeline)
        assertEquals(setOf("r3"), byKey.keys)
    }
}
