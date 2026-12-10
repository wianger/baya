package dev.wianger.collie.feature.terminal

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Terminal
import dev.wianger.collie.ui.CodeKeyboard
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.EmptyState
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.StatusDot
import kotlinx.coroutines.launch
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** Size a terminal starts at before a viewer takes it over. */
private const val COLS = 80
private const val ROWS = 24

/** The terminals of a host: which run, how each ended; start, open and kill them. */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
fun TerminalsScreen(
    collie: Collie,
    onOpen: (host: String, terminal: Int) -> Unit,
) {
    val hosts by collie.hosts.collectAsStateWithLifecycle()
    val all by collie.terminals.collectAsStateWithLifecycle()
    val linked = hosts.hosts.filter { it.linked }
    var chosen by rememberSaveable { mutableStateOf<String?>(null) }
    val host = linked.firstOrNull { it.id == chosen } ?: linked.firstOrNull()
    var running by remember { mutableStateOf(false) }
    LaunchedEffect(host?.id) { host?.let { collie.followTerminals(it.id) } }

    Scaffold(
        topBar = { TopAppBar(title = { Text(stringResource(R.string.terminals_title)) }) },
        floatingActionButton = {
            if (host != null) {
                FloatingActionButton(onClick = { running = true }) {
                    Icon(painterResource(Icons.drawable.ic_plus), stringResource(R.string.terminals_run))
                }
            }
        },
    ) { padding ->
        Column(Modifier.padding(padding).fillMaxSize()) {
            if (host == null) {
                EmptyState(Icons.drawable.ic_square_terminal, stringResource(R.string.terminals_no_host))
                return@Column
            }
            if (linked.size > 1) {
                FlowRow(Modifier.padding(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (h in linked) {
                        FilterChip(
                            selected = h == host,
                            onClick = { chosen = h.id },
                            label = { Text(h.label) },
                        )
                    }
                }
            }
            val listed = all[host.id]
            listed?.unavailable?.let {
                Text(
                    stringResource(R.string.terminals_unavailable, it),
                    color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.padding(16.dp),
                )
            }
            val terminals = listed?.terminals.orEmpty()
            if (listed != null && listed.unavailable == null && terminals.isEmpty()) {
                EmptyState(Icons.drawable.ic_square_terminal, stringResource(R.string.terminals_empty))
            }
            LazyColumn {
                items(terminals, key = { it.id }) { terminal ->
                    TerminalRow(
                        terminal,
                        onOpen = { onOpen(host.id, terminal.id) },
                        onKill = { collie.killTerminal(host.id, terminal.id) },
                    )
                    HorizontalDivider(Modifier.padding(start = 16.dp))
                }
            }
        }
    }
    if (running && host != null) {
        RunDialog(
            onDismiss = { running = false },
            run = { cwd, argv -> collie.runTerminal(host.id, cwd, argv, COLS, ROWS) },
            onStarted = { terminal ->
                running = false
                onOpen(host.id, terminal)
            },
        )
    }
}

@Composable
private fun TerminalRow(
    terminal: Terminal,
    onOpen: () -> Unit,
    onKill: () -> Unit,
) {
    val ended = terminal.ended != null
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(enabled = !ended, onClick = onOpen)
            .padding(start = 16.dp, top = 10.dp, bottom = 10.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        StatusDot(if (ended) Tokens.colors.idle else Tokens.colors.live)
        Column(Modifier.weight(1f).padding(start = 12.dp)) {
            Text(
                terminal.name ?: shortTitle(terminal.title).ifEmpty { terminal.argv.joinToString(" ") },
                style = MaterialTheme.typography.titleSmall,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                "${terminal.cwd} · ${terminal.cols}×${terminal.rows}",
                style = MaterialTheme.typography.bodySmall,
                fontFamily = JetBrainsMono,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            (terminal.ended ?: terminal.status)?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
        if (!ended) {
            IconButton(
                onClick = onKill,
            ) { Icon(painterResource(Icons.drawable.ic_power), stringResource(R.string.terminals_kill)) }
        }
    }
}

@Composable
private fun RunDialog(
    onDismiss: () -> Unit,
    run: suspend (cwd: String, argv: List<String>) -> Got<Int>,
    onStarted: (terminal: Int) -> Unit,
) {
    var cwd by rememberSaveable { mutableStateOf("") }
    var command by rememberSaveable { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.terminals_run)) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = cwd,
                    onValueChange = { cwd = it },
                    label = { Text(stringResource(R.string.terminals_cwd)) },
                    singleLine = true,
                    textStyle = CodeStyle,
                    keyboardOptions = CodeKeyboard,
                )
                OutlinedTextField(
                    value = command,
                    onValueChange = { command = it },
                    label = { Text(stringResource(R.string.terminals_command)) },
                    supportingText = { Text(stringResource(R.string.terminals_command_hint)) },
                    singleLine = true,
                    textStyle = CodeStyle,
                    keyboardOptions = CodeKeyboard,
                )
                error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            }
        },
        confirmButton = {
            TextButton(
                enabled = !busy && cwd.isNotBlank() && command.isNotBlank(),
                onClick = {
                    busy = true
                    scope.launch {
                        when (val started = run(cwd.trim(), command.trim().split(Regex("\\s+")))) {
                            is Got.Ok -> onStarted(started.value)
                            is Got.Failed -> error = started.why
                        }
                        busy = false
                    }
                },
            ) { Text(stringResource(R.string.terminals_start)) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.terminals_cancel)) } },
    )
}

/**
 * A title that is only a program's path (as a shell sets it before it
 * prints a prompt) says the program's name: `pwsh`, not
 * `C:\Program Files\PowerShell\7\pwsh.exe`.
 */
internal fun shortTitle(title: String): String {
    val path = title.trim()
    val name = path.substringAfterLast('\\').substringAfterLast('/')
    val isPath = name.isNotEmpty() && ' ' !in name && ('\\' in path || path.startsWith('/'))
    return if (isPath) name.removeSuffix(".exe").removeSuffix(".EXE") else title
}
