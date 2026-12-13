package dev.wianger.collie.core

import org.junit.Assert.assertEquals
import org.junit.Test

class KeptInTest {
    private fun kept(
        id: String,
        cwd: String,
        updated: Long?,
    ) = AgentSession(id, cwd, title = null, updated = updated, imported = null)

    @Test
    fun directoriesAndTheirSessionsGoNewestFirstAndUndatedLast() {
        val grouped =
            byDirectory(
                listOf(
                    kept("old", "/a", 1),
                    kept("undated-a", "/a", null),
                    kept("undated-c", "/c", null),
                    kept("new", "/b", 9),
                    kept("newer-a", "/a", 5),
                    kept("undated-c2", "/c", null),
                ),
            )
        assertEquals(listOf("/b", "/a", "/c"), grouped.map { it.cwd })
        assertEquals(listOf("newer-a", "old", "undated-a"), grouped[1].sessions.map { it.id })
        // Undated: in the agent's order.
        assertEquals(listOf("undated-c", "undated-c2"), grouped[2].sessions.map { it.id })
    }
}
