package dev.wianger.cockpit.feature.terminal

import dev.wianger.cockpit.core.TerminalColors

/** The app's dark surfaces, with a palette bright enough to read on them. */
private val Dark =
    TerminalColors(
        foreground = 0xE3E2E6,
        background = 0x121316,
        cursor = 0xB0C6FF,
        cursorText = 0x121316,
        preeditBackground = 0x343538,
        palette =
            listOf(
                0x3B3D42,
                0xF28B82,
                0x81C995,
                0xFDD663,
                0x8AB4F8,
                0xD7AEFB,
                0x78D9EC,
                0xC4C7CC,
                0x6F737A,
                0xF6AEA9,
                0xA8DAB5,
                0xFDE293,
                0xAECBFA,
                0xE9D2FD,
                0xA1E4F2,
                0xF1F3F4,
            ),
    )

/** The app's light surfaces; "white" stays dark enough to read on them. */
private val Light =
    TerminalColors(
        foreground = 0x1B1B1F,
        background = 0xFAF9FD,
        cursor = 0x2B5BB5,
        cursorText = 0xFFFFFF,
        preeditBackground = 0xE3E2E6,
        palette =
            listOf(
                0x1B1B1F,
                0xC5221F,
                0x188038,
                0xB06000,
                0x1A73E8,
                0x9334E6,
                0x007B83,
                0x5F6368,
                0x80868B,
                0xD93025,
                0x1E8E3E,
                0xC58400,
                0x4285F4,
                0xA142F4,
                0x12A4B8,
                0x3C4043,
            ),
    )

internal fun terminalColors(dark: Boolean) = if (dark) Dark else Light
