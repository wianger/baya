package dev.wianger.collie.feature.session

import dev.wianger.collie.core.Belongs
import dev.wianger.collie.core.HostTerminals
import dev.wianger.collie.core.Terminal
import org.junit.Assert.assertEquals
import org.junit.Test

class ShellTest {
    private fun term(
        id: Int,
        session: String? = "s",
        companion: Boolean = true,
        ended: String? = null,
    ) = Terminal(
        id = id,
        name = null,
        title = "sh",
        argv = emptyList(),
        cwd = "/w",
        cols = 80,
        rows = 24,
        status = null,
        ended = ended,
        belongs = session?.let { Belongs(it, companion, "tag$id") },
    )

    private fun state(
        vararg terms: Terminal,
        asking: Boolean = false,
    ) = shellState(offered = true, HostTerminals(terms.toList()), "s", asking)

    @Test
    fun theShellIsWhereTheHostsTerminalsSayItIs() {
        assertEquals(ShellState.Hidden, shellState(offered = false, null, "s", asking = false))
        assertEquals(ShellState.Loading, shellState(offered = true, null, "s", asking = false))
        assertEquals(
            ShellState.Unavailable("down"),
            shellState(offered = true, HostTerminals(unavailable = "down"), "s", asking = false),
        )
        // Another session's, a terminal its agent runs, and one of no session are not its shell.
        assertEquals(
            ShellState.None,
            state(term(1, session = "t"), term(2, companion = false), term(3, session = null)),
        )
        assertEquals(ShellState.Live(4), state(term(4), term(1, session = "t")))
        assertEquals(ShellState.Several(listOf(4, 5)), state(term(4), term(5)))
        assertEquals(ShellState.Ended, state(term(4, ended = "exited")))
        assertEquals(ShellState.Live(5), state(term(4, ended = "exited"), term(5)))
        assertEquals(ShellState.Starting, state(term(4), asking = true))
    }

    @Test
    fun onlyLiveShellsAreOfferedToStop() {
        val listed = HostTerminals(listOf(term(4), term(5, ended = "exited"), term(6, session = "t")))
        assertEquals(listOf(4), liveShells(listed, "s").map { it.id })
    }
}
