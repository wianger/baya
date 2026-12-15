package dev.wianger.collie.feature.terminal

import dev.wianger.collie.core.Belongs
import dev.wianger.collie.core.Liveness
import dev.wianger.collie.core.SessionSummary
import dev.wianger.collie.core.Terminal
import dev.wianger.collie.core.WorkspaceMode
import org.junit.Assert.assertEquals
import org.junit.Test

class GroupsTest {
    private fun term(
        id: Int,
        session: String? = null,
    ) = Terminal(id, null, "sh", emptyList(), "/w", 80, 24, null, null, session?.let { Belongs(it, true, "t$id") })

    private fun session(
        id: String,
        updated: Long,
        host: String = "h",
    ) = SessionSummary(
        host = host,
        id = id,
        title = "session $id",
        agent = "echo",
        workspace = "/w",
        workspaceMode = WorkspaceMode.Direct,
        landsOn = null,
        parent = null,
        run = null,
        liveness = Liveness.entries.first(),
        runningTurn = null,
        endedTurn = null,
        queued = 0,
        approvals = 0,
        updatedAtMs = updated,
    )

    @Test
    fun aSessionsTerminalsSitUnderItAfterTheHostsOwn() {
        val inbox = listOf(session("a", 1), session("b", 2), session("c", 3, host = "other"))
        val shown =
            groups(listOf(term(1, "a"), term(2), term(3, "b"), term(4, "a"), term(5, "c"), term(6, "gone")), "h", inbox)
        // Of no session, or of one this host's Inbox does not list: the host's own.
        assertEquals(
            listOf(null to listOf(2, 5, 6), "b" to listOf(3), "a" to listOf(1, 4)),
            shown.map { g -> g.session?.id to g.terminals.map { it.id } },
        )
    }
}
