package dev.wianger.cockpit.moonlight

import android.view.KeyEvent

/** Android's keys as the Windows virtual keys the streamer presses. */
object Keys {
    /** The Windows virtual key of Android's [keyCode], or `null` for a key Windows has no match for. */
    fun virtualKey(keyCode: Int): Int? =
        when (keyCode) {
            in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> VK_A + (keyCode - KeyEvent.KEYCODE_A)
            in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> VK_0 + (keyCode - KeyEvent.KEYCODE_0)
            in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> VK_F1 + (keyCode - KeyEvent.KEYCODE_F1)
            in KeyEvent.KEYCODE_NUMPAD_0..KeyEvent.KEYCODE_NUMPAD_9 ->
                VK_NUMPAD0 +
                    (keyCode - KeyEvent.KEYCODE_NUMPAD_0)
            else -> SINGLES[keyCode]
        }

    /** The streamer's modifier bits of Android's [metaState]. */
    fun modifiers(metaState: Int): Int {
        var modifiers = 0
        if (metaState and KeyEvent.META_SHIFT_ON != 0) modifiers = modifiers or MODIFIER_SHIFT
        if (metaState and KeyEvent.META_CTRL_ON != 0) modifiers = modifiers or MODIFIER_CTRL
        if (metaState and KeyEvent.META_ALT_ON != 0) modifiers = modifiers or MODIFIER_ALT
        if (metaState and KeyEvent.META_META_ON != 0) modifiers = modifiers or MODIFIER_META
        return modifiers
    }

    const val MODIFIER_SHIFT = 0x01
    const val MODIFIER_CTRL = 0x02
    const val MODIFIER_ALT = 0x04
    const val MODIFIER_META = 0x08

    const val VK_BACK = 0x08
    const val VK_TAB = 0x09
    const val VK_RETURN = 0x0D
    const val VK_ESCAPE = 0x1B
    const val VK_LEFT = 0x25
    const val VK_UP = 0x26
    const val VK_RIGHT = 0x27
    const val VK_DOWN = 0x28
    const val VK_DELETE = 0x2E
    const val VK_LCONTROL = 0xA2
    const val VK_LMENU = 0xA4
    const val VK_LWIN = 0x5B
    const val VK_LSHIFT = 0xA0

    private const val VK_A = 0x41
    private const val VK_0 = 0x30
    private const val VK_F1 = 0x70
    private const val VK_NUMPAD0 = 0x60

    private val SINGLES =
        mapOf(
            KeyEvent.KEYCODE_DEL to VK_BACK,
            KeyEvent.KEYCODE_TAB to VK_TAB,
            KeyEvent.KEYCODE_ENTER to VK_RETURN,
            KeyEvent.KEYCODE_NUMPAD_ENTER to VK_RETURN,
            KeyEvent.KEYCODE_ESCAPE to VK_ESCAPE,
            KeyEvent.KEYCODE_SPACE to 0x20,
            KeyEvent.KEYCODE_PAGE_UP to 0x21,
            KeyEvent.KEYCODE_PAGE_DOWN to 0x22,
            KeyEvent.KEYCODE_MOVE_END to 0x23,
            KeyEvent.KEYCODE_MOVE_HOME to 0x24,
            KeyEvent.KEYCODE_DPAD_LEFT to VK_LEFT,
            KeyEvent.KEYCODE_DPAD_UP to VK_UP,
            KeyEvent.KEYCODE_DPAD_RIGHT to VK_RIGHT,
            KeyEvent.KEYCODE_DPAD_DOWN to VK_DOWN,
            KeyEvent.KEYCODE_SYSRQ to 0x2C,
            KeyEvent.KEYCODE_INSERT to 0x2D,
            KeyEvent.KEYCODE_FORWARD_DEL to VK_DELETE,
            KeyEvent.KEYCODE_META_LEFT to VK_LWIN,
            KeyEvent.KEYCODE_META_RIGHT to 0x5C,
            KeyEvent.KEYCODE_MENU to 0x5D,
            KeyEvent.KEYCODE_NUMPAD_MULTIPLY to 0x6A,
            KeyEvent.KEYCODE_NUMPAD_ADD to 0x6B,
            KeyEvent.KEYCODE_NUMPAD_SUBTRACT to 0x6D,
            KeyEvent.KEYCODE_NUMPAD_DOT to 0x6E,
            KeyEvent.KEYCODE_NUMPAD_DIVIDE to 0x6F,
            KeyEvent.KEYCODE_NUM_LOCK to 0x90,
            KeyEvent.KEYCODE_SCROLL_LOCK to 0x91,
            KeyEvent.KEYCODE_BREAK to 0x13,
            KeyEvent.KEYCODE_CAPS_LOCK to 0x14,
            KeyEvent.KEYCODE_SHIFT_LEFT to VK_LSHIFT,
            KeyEvent.KEYCODE_SHIFT_RIGHT to 0xA1,
            KeyEvent.KEYCODE_CTRL_LEFT to VK_LCONTROL,
            KeyEvent.KEYCODE_CTRL_RIGHT to 0xA3,
            KeyEvent.KEYCODE_ALT_LEFT to VK_LMENU,
            KeyEvent.KEYCODE_ALT_RIGHT to 0xA5,
            KeyEvent.KEYCODE_SEMICOLON to 0xBA,
            KeyEvent.KEYCODE_EQUALS to 0xBB,
            KeyEvent.KEYCODE_COMMA to 0xBC,
            KeyEvent.KEYCODE_MINUS to 0xBD,
            KeyEvent.KEYCODE_PERIOD to 0xBE,
            KeyEvent.KEYCODE_SLASH to 0xBF,
            KeyEvent.KEYCODE_GRAVE to 0xC0,
            KeyEvent.KEYCODE_LEFT_BRACKET to 0xDB,
            KeyEvent.KEYCODE_BACKSLASH to 0xDC,
            KeyEvent.KEYCODE_RIGHT_BRACKET to 0xDD,
            KeyEvent.KEYCODE_APOSTROPHE to 0xDE,
        )
}
