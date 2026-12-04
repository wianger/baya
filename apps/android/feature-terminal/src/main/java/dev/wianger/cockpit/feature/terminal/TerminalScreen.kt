package dev.wianger.cockpit.feature.terminal

import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Got
import dev.wianger.cockpit.core.Key
import dev.wianger.cockpit.core.LiveTerminal
import dev.wianger.cockpit.core.Mods
import dev.wianger.cockpit.core.RenderBackend
import dev.wianger.cockpit.core.TerminalFonts
import dev.wianger.cockpit.ui.EmptyState
import dev.wianger.cockpit.ui.JetBrainsMono
import kotlin.math.roundToInt
import dev.wianger.cockpit.ui.R as Shared

/** The terminal open while its screen is: it outlives rotation, not leaving. */
private class TerminalModel(
    val opened: Got<LiveTerminal>,
) : ViewModel() {
    override fun onCleared() {
        (opened as? Got.Ok)?.value?.close()
    }
}

private fun bundledFonts(context: Context): TerminalFonts {
    fun read(id: Int) = context.resources.openRawResource(id).use { it.readBytes() }
    return TerminalFonts(
        regular = read(Shared.font.jetbrains_mono),
        italic = read(Shared.font.jetbrains_mono_italic),
        symbols = read(Shared.font.symbols_nerd_font_mono),
    )
}

/** Terminal [terminal] of [host], drawn live and typed into. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TerminalScreen(
    cockpit: Cockpit,
    host: String,
    terminal: Int,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val prefs by cockpit.renderPrefs.collectAsStateWithLifecycle()
    val fontPx = with(LocalDensity.current) { prefs.fontSp.sp.toPx() }.roundToInt()
    val colors = terminalColors(isSystemInDarkTheme())
    val model =
        viewModel(key = "terminal/$host/$terminal") {
            TerminalModel(cockpit.openTerminal(host, terminal, fontPx, colors) { bundledFonts(context) })
        }
    val all by cockpit.terminals.collectAsStateWithLifecycle()
    val detached by cockpit.detached.collectAsStateWithLifecycle()
    val listed = all[host]?.terminals?.firstOrNull { it.id == terminal }
    var diagnostics by rememberSaveable { mutableStateOf(false) }
    var hostView by remember { mutableStateOf<TerminalHostView?>(null) }
    LaunchedEffect(host) { cockpit.followTerminals(host) }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        listed?.let { it.name ?: it.title.ifEmpty { it.argv.joinToString(" ") } }
                            ?: stringResource(R.string.terminal_title, terminal),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(painterResource(Shared.drawable.ic_arrow_left), stringResource(R.string.terminal_back))
                    }
                },
                actions = {
                    val live = (model.opened as? Got.Ok)?.value
                    if (live != null) {
                        TextButton(
                            onClick = { hostView?.let { live.takeOver(it.width, it.height) } },
                        ) { Text(stringResource(R.string.terminal_take_over)) }
                    }
                    IconButton(onClick = { diagnostics = true }) {
                        Icon(painterResource(Shared.drawable.ic_wrench), stringResource(R.string.terminal_diagnostics))
                    }
                },
            )
        },
    ) { padding ->
        Column(
            Modifier
                .padding(padding)
                .consumeWindowInsets(padding)
                .imePadding()
                .fillMaxSize(),
        ) {
            val live =
                when (val opened = model.opened) {
                    is Got.Failed -> {
                        EmptyState(Shared.drawable.ic_triangle_alert, opened.why)
                        return@Column
                    }
                    is Got.Ok -> opened.value
                }
            (detached[host to terminal] ?: listed?.ended)?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onErrorContainer,
                    modifier =
                        Modifier
                            .fillMaxWidth()
                            .background(MaterialTheme.colorScheme.errorContainer)
                            .padding(horizontal = 16.dp, vertical = 6.dp),
                )
            }
            var sticky by remember { mutableStateOf(Mods.NONE) }
            val info by live.info.collectAsStateWithLifecycle()
            val picture by live.picture.collectAsStateWithLifecycle()
            LaunchedEffect(live, fontPx, colors, prefs) { live.settings(fontPx, colors, prefs) }
            Box(Modifier.weight(1f).fillMaxWidth().background(Color(0xFF000000.toInt() or colors.background))) {
                AndroidView(
                    factory = { context ->
                        TerminalHostView(context, live, sticky = { sticky }, used = { sticky = Mods.NONE }).also {
                            hostView = it
                        }
                    },
                    update = { view ->
                        if (info?.backend == RenderBackend.Canvas) view.useCanvas()
                        view.show(picture)
                    },
                    onRelease = { hostView = null },
                    modifier = Modifier.fillMaxSize(),
                )
            }
            KeyBar(
                sticky = sticky,
                onSticky = { sticky = it },
                press = { key -> hostView?.press(key) },
                type = { text -> hostView?.typeText(text) },
                paste = {
                    context
                        .getSystemService(ClipboardManager::class.java)
                        .primaryClip
                        ?.takeIf { it.itemCount > 0 }
                        ?.getItemAt(0)
                        ?.coerceToText(context)
                        ?.let { live.paste(it.toString()) }
                },
                keyboard = { hostView?.showKeyboard() },
            )
            if (diagnostics) {
                DiagnosticsSheet(
                    live = live,
                    prefs = prefs,
                    onPrefs = cockpit::setRenderPrefs,
                    onDismiss = { diagnostics = false },
                )
            }
        }
    }
}

/** What a phone keyboard lacks: modifiers that latch for one key, and keys. */
@Composable
private fun KeyBar(
    sticky: Mods,
    onSticky: (Mods) -> Unit,
    press: (Key) -> Unit,
    type: (String) -> Unit,
    paste: () -> Unit,
    keyboard: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surfaceContainer)
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 4.dp, vertical = 2.dp),
        horizontalArrangement = Arrangement.spacedBy(2.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        BarKey("⌨", onClick = keyboard)
        BarKey("Esc") { press(Key.Escape) }
        BarKey("Tab") { press(Key.Tab) }
        Latch("Ctrl", sticky.ctrl) { onSticky(sticky.copy(ctrl = !sticky.ctrl)) }
        Latch("Alt", sticky.alt) { onSticky(sticky.copy(alt = !sticky.alt)) }
        Latch("Shift", sticky.shift) { onSticky(sticky.copy(shift = !sticky.shift)) }
        BarKey("←") { press(Key.Left) }
        BarKey("↓") { press(Key.Down) }
        BarKey("↑") { press(Key.Up) }
        BarKey("→") { press(Key.Right) }
        BarKey("Home") { press(Key.Home) }
        BarKey("End") { press(Key.End) }
        BarKey("PgUp") { press(Key.PageUp) }
        BarKey("PgDn") { press(Key.PageDown) }
        for (symbol in listOf("|", "~", "/", "-", "_", "`")) BarKey(symbol) { type(symbol) }
        BarKey(stringResource(R.string.terminal_paste), onClick = paste)
    }
}

@Composable
private fun BarKey(
    label: String,
    onClick: () -> Unit,
) = TextButton(onClick = onClick) { Text(label, fontFamily = JetBrainsMono, fontSize = 13.sp) }

@Composable
private fun Latch(
    label: String,
    on: Boolean,
    onClick: () -> Unit,
) = if (on) {
    FilledTonalButton(onClick = onClick) { Text(label, fontFamily = JetBrainsMono, fontSize = 13.sp) }
} else {
    OutlinedButton(onClick = onClick) { Text(label, fontFamily = JetBrainsMono, fontSize = 13.sp) }
}
