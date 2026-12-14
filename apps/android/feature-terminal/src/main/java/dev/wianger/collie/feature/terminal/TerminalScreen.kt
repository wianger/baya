package dev.wianger.collie.feature.terminal

import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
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
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.LiveTerminal
import dev.wianger.collie.core.Mods
import dev.wianger.collie.core.RenderBackend
import dev.wianger.collie.core.TerminalFonts
import dev.wianger.collie.ui.EmptyState
import kotlinx.coroutines.delay
import kotlin.math.roundToInt
import dev.wianger.collie.ui.R as Shared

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
    collie: Collie,
    host: String,
    terminal: Int,
    onBack: () -> Unit,
    onImage: (key: String) -> Unit,
) {
    val context = LocalContext.current
    val prefs by collie.renderPrefs.collectAsStateWithLifecycle()
    val fontPx = with(LocalDensity.current) { prefs.fontSp.sp.toPx() }.roundToInt()
    val colors = terminalColors(isSystemInDarkTheme())
    val model =
        viewModel(key = "terminal/$host/$terminal") {
            TerminalModel(collie.openTerminal(host, terminal, fontPx, colors) { bundledFonts(context) })
        }
    val all by collie.terminals.collectAsStateWithLifecycle()
    val detached by collie.detached.collectAsStateWithLifecycle()
    val listed = all[host]?.terminals?.firstOrNull { it.id == terminal }
    var diagnostics by rememberSaveable { mutableStateOf(false) }
    var hostView by remember { mutableStateOf<TerminalHostView?>(null) }
    LaunchedEffect(host) { collie.followTerminals(host) }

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
            val ended = detached[host to terminal] ?: listed?.ended
            if (ended != null) {
                Banner(ended, error = true)
            } else {
                TypingNotice(live)
            }
            var sticky by remember { mutableStateOf(Mods.NONE) }
            val info by live.info.collectAsStateWithLifecycle()
            val picture by live.picture.collectAsStateWithLifecycle()
            LaunchedEffect(live, fontPx, colors, prefs) { live.settings(fontPx, colors, prefs) }
            Box(Modifier.weight(1f).fillMaxWidth().background(Color(0xFF000000.toInt() or colors.background))) {
                AndroidView(
                    factory = { context ->
                        TerminalHostView(
                            context,
                            live,
                            sticky = { sticky },
                            used = { sticky = Mods.NONE },
                            onImage = { key ->
                                live.imagePreview(key)?.let { collie.holdPreview(host, key, it) }
                                onImage(key)
                            },
                        ).also {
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
                hold = { key -> hostView?.hold(key) },
                letGo = { hostView?.letGo() },
                type = { text -> hostView?.typeText(text) },
                paste = {
                    context
                        .getSystemService(ClipboardManager::class.java)
                        .primaryClip
                        ?.takeIf { it.itemCount > 0 }
                        ?.getItemAt(0)
                        ?.coerceToText(context)
                        ?.let { hostView?.paste(it.toString()) }
                },
                keyboard = { hostView?.showKeyboard() },
            )
            if (diagnostics) {
                DiagnosticsSheet(
                    live = live,
                    prefs = prefs,
                    onPrefs = collie::setRenderPrefs,
                    onDismiss = { diagnostics = false },
                )
            }
        }
    }
}

/** How long the screen may be behind before it is said to be. */
private const val STALE_AFTER_MS = 500L

/** How long "not sent" stays. */
private const val UNSENT_FOR_MS = 2500L

/**
 * Whether what is typed reaches the terminal: said once a screen that was
 * the host's has been behind for a moment (the link went, or it is attached
 * again), and for a while after keys were not sent.
 */
@Composable
private fun TypingNotice(live: LiveTerminal) {
    val typing by live.live.collectAsStateWithLifecycle()
    val unsent by live.unsent.collectAsStateWithLifecycle()
    var wasLive by remember { mutableStateOf(false) }
    var stale by remember { mutableStateOf(false) }
    var dropped by remember { mutableStateOf(false) }
    LaunchedEffect(typing) {
        if (typing) {
            wasLive = true
            stale = false
        } else {
            delay(STALE_AFTER_MS)
            stale = wasLive
        }
    }
    LaunchedEffect(unsent) {
        if (unsent > 0) {
            dropped = true
            delay(UNSENT_FOR_MS)
            dropped = false
        }
    }
    when {
        dropped -> Banner(stringResource(R.string.terminal_unsent), error = true)
        stale -> Banner(stringResource(R.string.terminal_reconnecting), error = false)
    }
}

@Composable
private fun Banner(
    text: String,
    error: Boolean,
) {
    val colors = MaterialTheme.colorScheme
    Text(
        text,
        style = MaterialTheme.typography.bodySmall,
        color = if (error) colors.onErrorContainer else colors.onSecondaryContainer,
        modifier =
            Modifier
                .fillMaxWidth()
                .background(if (error) colors.errorContainer else colors.secondaryContainer)
                .padding(horizontal = 16.dp, vertical = 6.dp),
    )
}
