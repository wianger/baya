package dev.wianger.cockpit.core.link

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class HoldTest {
    private val idle = Activity(hosts = 1, turns = 0, approvals = 0, sessions = 0, terminals = 0)
    private val away = Presence.Away(sinceMs = 1_000)

    @Test
    fun `nothing going lets the links go`() {
        assertNull(hold(idle, Presence.Visible, dismissed = false, nowMs = 0))
        assertNull(hold(idle, away, dismissed = false, nowMs = 2_000))
    }

    @Test
    fun `work keeps them for as long as it lasts`() {
        val busy = idle.copy(turns = 2, approvals = 1, terminals = 1)
        val expected = Hold.Busy(hosts = 1, turns = 2, approvals = 1)
        assertEquals(expected, hold(busy, Presence.Visible, dismissed = false, nowMs = 0))
        assertEquals(expected, hold(busy, away, dismissed = false, nowMs = 1_000 + 10 * VIEWING_GRACE_MS))
    }

    @Test
    fun `something open keeps them a while after the app goes away`() {
        val viewing = idle.copy(sessions = 1, terminals = 2)
        assertEquals(
            Hold.Viewing(hosts = 1, sessions = 1, terminals = 2, untilMs = null),
            hold(viewing, Presence.Visible, dismissed = false, nowMs = 0),
        )
        val until = 1_000 + VIEWING_GRACE_MS
        assertEquals(
            Hold.Viewing(hosts = 1, sessions = 1, terminals = 2, untilMs = until),
            hold(viewing, away, dismissed = false, nowMs = until - 1),
        )
        assertNull(hold(viewing, away, dismissed = false, nowMs = until))
    }

    @Test
    fun `disconnecting or having no host overrides everything`() {
        val busy = idle.copy(turns = 1, sessions = 1)
        assertNull(hold(busy, Presence.Visible, dismissed = true, nowMs = 0))
        assertNull(hold(busy.copy(hosts = 0), Presence.Visible, dismissed = false, nowMs = 0))
    }
}
