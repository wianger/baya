package dev.wianger.cockpit.moonlight

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

/** What is read from the streamer and sent to it, without a streamer. */
class WireTest {
    @Test
    fun anAnswerKeepsItsFieldsAndApps() {
        val answer =
            Answer.parse(
                """
                <?xml version="1.0" encoding="utf-8"?>
                <root status_code="200">
                  <appversion>7.1.431.-1</appversion>
                  <PairStatus>1</PairStatus>
                  <App><IsHdrSupported>0</IsHdrSupported><AppTitle>Desktop &amp; more</AppTitle><ID>881448767</ID></App>
                  <App><AppTitle>Steam Big Picture</AppTitle><ID>1093255277</ID></App>
                  <App><AppTitle>No id</AppTitle></App>
                </root>
                """.trimIndent(),
            )
        assertEquals("7.1.431.-1", answer["appversion"])
        assertEquals("1", answer.require("PairStatus"))
        assertNull(answer["currentgame"])
        assertEquals(listOf(App(881448767, "Desktop & more"), App(1093255277, "Steam Big Picture")), answer.apps)
    }

    @Test
    fun aRefusalIsAnError() {
        val error =
            assertThrows(MoonlightException::class.java) {
                Answer.parse(
                    """<root status_code="401" status_message="The client is not authorized. Certificate verification failed."/>""",
                )
            }
        assertEquals(
            "the host's streamer refused: The client is not authorized. Certificate verification failed.",
            error.message,
        )
        assertThrows(MoonlightException::class.java) { Answer.parse("not xml") }
        assertThrows(
            MoonlightException::class.java,
        ) { Answer.parse("""<root status_code="200"/>""").require("appversion") }
    }

    @Test
    fun theCoresLaunchQueryBecomesPairs() {
        assertEquals(listOf("corever" to "1", "flag" to ""), Moonlight.query("&corever=1&flag"))
        assertEquals(emptyList<Pair<String, String>>(), Moonlight.query(""))
    }

    @Test
    fun keysAreWindowsVirtualKeys() {
        assertEquals(0x41, Keys.virtualKey(KeyEvent.KEYCODE_A))
        assertEquals(0x5A, Keys.virtualKey(KeyEvent.KEYCODE_Z))
        assertEquals(0x30, Keys.virtualKey(KeyEvent.KEYCODE_0))
        assertEquals(0x7B, Keys.virtualKey(KeyEvent.KEYCODE_F12))
        assertEquals(0x69, Keys.virtualKey(KeyEvent.KEYCODE_NUMPAD_9))
        assertEquals(Keys.VK_BACK, Keys.virtualKey(KeyEvent.KEYCODE_DEL))
        assertEquals(Keys.VK_DELETE, Keys.virtualKey(KeyEvent.KEYCODE_FORWARD_DEL))
        assertEquals(Keys.VK_RETURN, Keys.virtualKey(KeyEvent.KEYCODE_ENTER))
        assertEquals(Keys.VK_LEFT, Keys.virtualKey(KeyEvent.KEYCODE_DPAD_LEFT))
        assertEquals(0xC0, Keys.virtualKey(KeyEvent.KEYCODE_GRAVE))
        assertNull(Keys.virtualKey(KeyEvent.KEYCODE_VOLUME_UP))
        assertEquals(
            Keys.MODIFIER_SHIFT or Keys.MODIFIER_CTRL or Keys.MODIFIER_ALT or Keys.MODIFIER_META,
            Keys.modifiers(
                KeyEvent.META_SHIFT_ON or KeyEvent.META_CTRL_ON or KeyEvent.META_ALT_ON or KeyEvent.META_META_ON,
            ),
        )
        assertEquals(0, Keys.modifiers(0))
    }
}
