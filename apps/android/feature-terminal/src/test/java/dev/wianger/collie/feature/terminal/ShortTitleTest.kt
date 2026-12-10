package dev.wianger.collie.feature.terminal

import org.junit.Assert.assertEquals
import org.junit.Test

class ShortTitleTest {
    @Test
    fun aProgramsPathSaysItsName() {
        assertEquals("pwsh", shortTitle("C:\\Program Files\\PowerShell\\7\\pwsh.exe"))
        assertEquals("bash", shortTitle("/usr/bin/bash"))
    }

    @Test
    fun anyOtherTitleIsKept() {
        assertEquals("vim notes.md", shortTitle("vim notes.md"))
        assertEquals("~/src: cargo test", shortTitle("~/src: cargo test"))
        assertEquals("", shortTitle(""))
    }
}
