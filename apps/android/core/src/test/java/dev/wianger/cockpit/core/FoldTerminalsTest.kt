package dev.wianger.cockpit.core

import org.junit.Assert.assertEquals
import org.junit.Test

class FoldTerminalsTest {
    private fun command(id: String) = Entry.Command(id, "ls", null, "README.md", truncated = false, exit = "exit 0")

    private fun call(vararg terminals: String) =
        Entry.ToolCall(
            title = "ls",
            kind = "execute",
            status = "completed",
            input = null,
            locations = emptyList(),
            output = terminals.map { ToolOutput.Terminal(it) },
        )

    @Test
    fun aTerminalAToolCallNamesLeavesTheRows() {
        val rows =
            listOf(
                TimelineRow("e:1", command("t1")),
                TimelineRow("e:2", call("t1")),
                TimelineRow("e:3", command("t2")),
            )
        val (shown, terminals) = foldTerminals(rows)
        assertEquals(listOf("e:2", "e:3"), shown.map { it.key })
        assertEquals(mapOf("t1" to command("t1")), terminals)
    }

    @Test
    fun aToolCallNamingAnUnknownTerminalChangesNothing() {
        val rows = listOf(TimelineRow("e:1", call("gone")), TimelineRow("e:2", command("t1")))
        val (shown, terminals) = foldTerminals(rows)
        assertEquals(rows, shown)
        assertEquals(emptyMap<String, Entry.Command>(), terminals)
    }
}
