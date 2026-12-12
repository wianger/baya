package dev.wianger.collie.feature.terminal

import android.os.SystemClock
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.indication
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import dev.wianger.collie.core.Key
import dev.wianger.collie.core.Mods
import dev.wianger.collie.ui.JetBrainsMono
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * What a phone keyboard lacks, in one row that always fits: Esc, Tab, a
 * latching Ctrl and the arrows, which repeat while held. The rest (Alt and
 * Shift, the paging keys, symbols, F1–F12, the keyboard, paste) is one tap
 * away on a palette above the row, which closes once a key is pressed.
 */
@Composable
internal fun KeyBar(
    sticky: Mods,
    onSticky: (Mods) -> Unit,
    press: (Key) -> Unit,
    hold: (Key) -> Unit,
    letGo: () -> Unit,
    type: (String) -> Unit,
    paste: () -> Unit,
    keyboard: () -> Unit,
) {
    var more by remember { mutableStateOf(false) }
    // A tap on ⋯ while open closes it as a tap outside first: not again.
    var closedAt by remember { mutableLongStateOf(0L) }
    Box {
        Row(
            Modifier
                .fillMaxWidth()
                .background(MaterialTheme.colorScheme.surfaceContainer)
                .padding(horizontal = 2.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BarKey("Esc") { press(Key.Escape) }
            BarKey("Tab") { press(Key.Tab) }
            Latch("Ctrl", sticky.ctrl) { onSticky(sticky.copy(ctrl = !sticky.ctrl)) }
            for ((label, key) in ARROWS) RepeatKey(label, key, hold, letGo)
            // Lit while a modifier on the palette is latched, so it is
            // never armed out of sight.
            BarKey("⋯", lit = more || sticky.alt || sticky.shift) {
                more = !more && SystemClock.uptimeMillis() - closedAt > REOPEN_AFTER_MS
            }
        }
        if (more) {
            Popup(
                popupPositionProvider = Above,
                onDismissRequest = {
                    more = false
                    closedAt = SystemClock.uptimeMillis()
                },
                // The keyboard stays up.
                properties = PopupProperties(focusable = false),
            ) {
                Palette(
                    sticky = sticky,
                    onSticky = onSticky,
                    pressed = { action ->
                        action()
                        more = false
                    },
                    press = press,
                    type = type,
                    paste = paste,
                    keyboard = keyboard,
                )
            }
        }
    }
}

/** The keys one tap away. A latch keeps it open; any other key closes it. */
@Composable
private fun Palette(
    sticky: Mods,
    onSticky: (Mods) -> Unit,
    pressed: (() -> Unit) -> Unit,
    press: (Key) -> Unit,
    type: (String) -> Unit,
    paste: () -> Unit,
    keyboard: () -> Unit,
) {
    Column(
        Modifier
            .fillMaxWidth()
            .background(
                MaterialTheme.colorScheme.surfaceContainerHigh,
                RoundedCornerShape(topStart = 12.dp, topEnd = 12.dp),
            ).padding(2.dp),
    ) {
        Row {
            Latch("Alt", sticky.alt) { onSticky(sticky.copy(alt = !sticky.alt)) }
            Latch("Shift", sticky.shift) { onSticky(sticky.copy(shift = !sticky.shift)) }
            for ((label, key) in PAGING) BarKey(label) { pressed { press(key) } }
        }
        Row { for (symbol in SYMBOLS) BarKey(symbol) { pressed { type(symbol) } } }
        for (row in 0 until 2) {
            Row {
                for (n in 1..6) {
                    val f = row * 6 + n
                    BarKey("F$f") { pressed { press(Key.Function(f)) } }
                }
            }
        }
        Row {
            BarKey("⌨") { pressed(keyboard) }
            BarKey(stringResource(R.string.terminal_paste)) { pressed(paste) }
        }
    }
}

/** Puts the palette right above the row, as wide as it. */
private object Above : PopupPositionProvider {
    override fun calculatePosition(
        anchorBounds: IntRect,
        windowSize: IntSize,
        layoutDirection: LayoutDirection,
        popupContentSize: IntSize,
    ) = IntOffset(anchorBounds.left, anchorBounds.top - popupContentSize.height)
}

@Composable
private fun RowScope.BarKey(
    label: String,
    lit: Boolean = false,
    onClick: () -> Unit,
) = KeyFace(label, lit, Modifier.clickable(role = Role.Button, onClick = onClick))

@Composable
private fun RowScope.Latch(
    label: String,
    on: Boolean,
    onClick: () -> Unit,
) = KeyFace(label, on, Modifier.clickable(role = Role.Switch, onClick = onClick))

/** A key sent once as it goes down, then again and again while held. */
@Composable
private fun RowScope.RepeatKey(
    label: String,
    key: Key,
    hold: (Key) -> Unit,
    letGo: () -> Unit,
) {
    val interactions = remember { MutableInteractionSource() }
    val scope = rememberCoroutineScope()
    KeyFace(
        label,
        lit = false,
        Modifier
            .indication(interactions, ripple())
            .pointerInput(key) {
                detectTapGestures(
                    onPress = { at ->
                        val press = PressInteraction.Press(at)
                        interactions.emit(press)
                        hold(key)
                        val repeating =
                            scope.launch {
                                delay(REPEAT_AFTER_MS)
                                while (true) {
                                    hold(key)
                                    delay(REPEAT_EVERY_MS)
                                }
                            }
                        val released = tryAwaitRelease()
                        repeating.cancel()
                        letGo()
                        interactions.emit(
                            if (released) PressInteraction.Release(press) else PressInteraction.Cancel(press),
                        )
                    },
                )
            },
    )
}

@Composable
private fun RowScope.KeyFace(
    label: String,
    lit: Boolean,
    modifier: Modifier = Modifier,
) {
    val colors = MaterialTheme.colorScheme
    Box(
        Modifier
            .weight(1f)
            .heightIn(min = 44.dp)
            .padding(1.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(if (lit) colors.secondaryContainer else colors.surfaceContainer)
            .then(modifier),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label,
            fontFamily = JetBrainsMono,
            fontSize = 13.sp,
            maxLines = 1,
            color = if (lit) colors.onSecondaryContainer else colors.onSurface,
        )
    }
}

private val ARROWS = listOf("←" to Key.Left, "↓" to Key.Down, "↑" to Key.Up, "→" to Key.Right)
private val PAGING = listOf("Home" to Key.Home, "End" to Key.End, "PgUp" to Key.PageUp, "PgDn" to Key.PageDown)
private val SYMBOLS = listOf("|", "~", "/", "-", "_", "`")
private const val REPEAT_AFTER_MS = 400L
private const val REPEAT_EVERY_MS = 50L
private const val REOPEN_AFTER_MS = 300L
