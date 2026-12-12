package dev.wianger.collie.feature.terminal

import dev.wianger.collie.core.Terminal
import org.junit.Assert.assertEquals
import org.junit.Test

class TitlesTest {
    private fun term(
        cwd: String,
        title: String = "",
        name: String? = null,
        argv: List<String> = listOf("C:\\Program Files\\PowerShell\\7\\pwsh.exe"),
    ) = Terminal(0, name, title, argv, cwd, 80, 24, null, null)

    @Test
    fun aShellsOwnNameGivesWayToItsFolder() {
        val shell = term("C:\\src\\baya", title = "C:\\Program Files\\PowerShell\\7\\pwsh.exe")
        assertEquals(listOf("baya"), titles(listOf(shell)))
    }

    @Test
    fun aNameOrATitleTheProgramSetComesFirst() {
        assertEquals(
            listOf("build", "vim notes.md"),
            titles(
                listOf(
                    term("/home/me", name = "build"),
                    term("/home/me", title = "vim notes.md", argv = listOf("bash")),
                ),
            ),
        )
    }

    @Test
    fun alikeTitlesAreNumberedInOrder() {
        val rows = listOf(term("C:\\baya"), term("D:\\other"), term("C:\\baya"))
        assertEquals(listOf("baya #1", "other", "baya #2"), titles(rows))
    }

    @Test
    fun rootsStayRootsAndTrailingSeparatorsGo() {
        assertEquals("C:\\", folder("C:\\"))
        assertEquals("/", folder("/"))
        assertEquals("src", folder("/home/me/src/"))
        assertEquals("pwsh", program(term("C:\\")))
    }
}
