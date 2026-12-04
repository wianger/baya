package dev.wianger.cockpit.core.link

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class HoldTest {
    private val idle = Hold(hosts = 2, turns = 0, approvals = 0)

    @Test
    fun `a host keeps the links, busy or not`() {
        assertEquals(idle, hold(idle, dismissed = false))
        val busy = idle.copy(turns = 1, approvals = 3)
        assertEquals(busy, hold(busy, dismissed = false))
    }

    @Test
    fun `disconnecting or having no host lets them go`() {
        assertNull(hold(idle.copy(turns = 1), dismissed = true))
        assertNull(hold(idle.copy(hosts = 0, approvals = 1), dismissed = false))
    }
}
