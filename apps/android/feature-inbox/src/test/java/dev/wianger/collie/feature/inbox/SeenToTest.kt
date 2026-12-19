package dev.wianger.collie.feature.inbox

import dev.wianger.collie.core.CleanupPhase
import dev.wianger.collie.core.DeleteEnd
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.Why
import org.junit.Assert.assertEquals
import org.junit.Test

class SeenToTest {
    private val words =
        SeenToWords(
            done = "done on %1\$s",
            left = "left on %1\$s: %2\$s",
            givenUp = "given up on %1\$s: %2\$s",
            notDone = "not done on %1\$s",
            unknown = "unknown on %1\$s",
            refused = "refused: %1\$s",
        )

    private fun told(end: DeleteEnd) = told(end, "desk", words) { it.refused.detail }

    @Test
    fun only_shells_given_up_on_offer_a_retry() {
        assertEquals(Told("done on desk", false), told(DeleteEnd.Shells(emptyList(), CleanupPhase.Settled)))
        assertEquals(
            Told("left on desk: 3: busy", false),
            told(DeleteEnd.Shells(listOf("3: busy"), CleanupPhase.InProgress)),
        )
        assertEquals(
            Told("given up on desk: 3: busy", true),
            told(DeleteEnd.Shells(listOf("3: busy"), CleanupPhase.Exhausted)),
        )
    }

    @Test
    fun a_delete_never_done_says_why() {
        val refused = { why: Why -> DeleteEnd.NotDeleted(Outcome.Refused(why, "its words")) }
        assertEquals(Told("not done on desk", false), told(refused(Why.SessionLive)))
        assertEquals(Told("unknown on desk", false), told(refused(Why.NoSuchSession)))
        assertEquals(Told("refused: its words", false), told(refused(Why.Other)))
    }
}
