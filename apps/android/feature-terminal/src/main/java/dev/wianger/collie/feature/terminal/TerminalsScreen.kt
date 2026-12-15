package dev.wianger.collie.feature.terminal

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.SessionSummary
import dev.wianger.collie.core.Terminal
import dev.wianger.collie.core.reach
import dev.wianger.collie.ui.CardRow
import dev.wianger.collie.ui.ChoicePill
import dev.wianger.collie.ui.CodeKeyboard
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.EmptyState
import dev.wianger.collie.ui.Field
import dev.wianger.collie.ui.HostHeading
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.StatusDot
import dev.wianger.collie.ui.TabTopBar
import kotlinx.coroutines.launch
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** Size a terminal starts at before a viewer takes it over. */
private const val COLS = 80
private const val ROWS = 24

/**
 * Every linked host's terminals, grouped by host as the inbox groups
 * sessions: which run, how each ended; start, open and end them.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TerminalsScreen(
    collie: Collie,
    onOpen: (host: String, terminal: Int) -> Unit,
) {
    val hosts by collie.hosts.collectAsStateWithLifecycle()
    val all by collie.terminals.collectAsStateWithLifecycle()
    val inbox by collie.inbox.collectAsStateWithLifecycle()
    val linked = hosts.hosts.filter { it.linked }
    val ids = linked.map { it.id }
    // Followed while shown: a session's screen may follow one too.
    DisposableEffect(ids) {
        ids.forEach { collie.followTerminals(it) }
        onDispose { ids.forEach { collie.unfollowTerminals(it) } }
    }
    val list = rememberLazyListState()
    var running by remember { mutableStateOf(false) }
    var ending by remember { mutableStateOf<Ending?>(null) }
    val resources = LocalResources.current
    val scope = rememberCoroutineScope()

    Scaffold(
        topBar = {
            TabTopBar(list, title = {
                Text(stringResource(R.string.terminals_title), style = MaterialTheme.typography.headlineSmall)
            })
        },
        floatingActionButton = {
            if (linked.isNotEmpty()) {
                ExtendedFloatingActionButton(
                    onClick = { running = true },
                    icon = { Icon(painterResource(Icons.drawable.ic_plus), null) },
                    text = { Text(stringResource(R.string.terminals_run)) },
                    containerColor = MaterialTheme.colorScheme.primary,
                    contentColor = MaterialTheme.colorScheme.onPrimary,
                )
            }
        },
        containerColor = MaterialTheme.colorScheme.background,
    ) { padding ->
        Box(Modifier.padding(padding).fillMaxSize()) {
            // Hosts with something to show: terminals, or why they cannot be listed.
            val shown =
                linked.filter {
                    all[it.id]?.let { l -> l.terminals.isNotEmpty() || l.unavailable != null } ==
                        true
                }
            when {
                linked.isEmpty() -> EmptyState(Icons.drawable.ic_server, stringResource(R.string.terminals_no_host))
                shown.isEmpty() && linked.all { all[it.id] != null } ->
                    EmptyState(Icons.drawable.ic_square_terminal, stringResource(R.string.terminals_empty))
                else ->
                    LazyColumn(
                        state = list,
                        // Gaps are each item's own: the rows of one card touch.
                        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 96.dp),
                    ) {
                        shown.forEachIndexed { index, host ->
                            val listed = all.getValue(host.id)
                            item(key = "h:${host.id}") {
                                HostHeading(
                                    host.label,
                                    linked = true,
                                    reach = reach(host, resources),
                                    modifier =
                                        Modifier
                                            .animateItem(placementSpec = CollieMotion.GentleOffset)
                                            .padding(top = if (index == 0) 8.dp else 24.dp, bottom = 8.dp),
                                )
                            }
                            listed.unavailable?.let { why ->
                                item(key = "u:${host.id}") {
                                    Text(
                                        stringResource(R.string.terminals_unavailable, why),
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.error,
                                        modifier = Modifier.padding(horizontal = 4.dp, vertical = 4.dp),
                                    )
                                }
                            }
                            val titles = titles(listed.terminals).let { t -> listed.terminals.zip(t).toMap() }
                            // The host's own first, then each session's, under its name.
                            for (group in groups(listed.terminals, host.id, inbox)) {
                                group.session?.let { session ->
                                    item(key = "s:${host.id}:${session.id}") {
                                        Text(
                                            session.title,
                                            style = MaterialTheme.typography.labelMedium,
                                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            modifier =
                                                Modifier
                                                    .animateItem(placementSpec = CollieMotion.GentleOffset)
                                                    .padding(start = 4.dp, top = 12.dp, bottom = 6.dp),
                                        )
                                    }
                                }
                                group.terminals.forEachIndexed { i, terminal ->
                                    val title = titles.getValue(terminal)
                                    item(key = "t:${host.id}:${terminal.id}") {
                                        CardRow(
                                            first = i == 0,
                                            last = i == group.terminals.lastIndex,
                                            modifier = Modifier.animateItem(placementSpec = CollieMotion.GentleOffset),
                                        ) {
                                            TerminalRow(
                                                terminal,
                                                title,
                                                onOpen = { onOpen(host.id, terminal.id) },
                                                onEnd = { ending = Ending(host, terminal, title) },
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
            }
        }
    }
    if (running && linked.isNotEmpty()) {
        RunSheet(
            hosts = linked,
            onDismiss = { running = false },
            run = { host, cwd, argv -> collie.runTerminal(host, cwd, argv, COLS, ROWS) },
            onStarted = { host, terminal ->
                running = false
                onOpen(host, terminal)
            },
        )
    }
    ending?.let { end ->
        AlertDialog(
            onDismissRequest = { ending = null },
            title = { Text(stringResource(R.string.terminals_end_title, end.title)) },
            text = {
                Text(
                    end.refused?.let { stringResource(R.string.terminals_end_refused, it) }
                        ?: stringResource(R.string.terminals_end_text, end.host.label),
                )
            },
            confirmButton = {
                TextButton(
                    enabled = !end.ending,
                    onClick = {
                        ending = end.copy(ending = true, refused = null)
                        scope.launch {
                            // Done: the row turns ended when the host's list
                            // says so. Refused: the dialog says why.
                            val got = collie.killTerminal(end.host.id, end.terminal.id)
                            ending =
                                when (got) {
                                    is Got.Ok -> null
                                    is Got.Failed -> ending?.copy(ending = false, refused = got.why)
                                }
                        }
                    },
                ) { Text(stringResource(R.string.terminals_end), color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = {
                TextButton(
                    onClick = { ending = null },
                ) { Text(stringResource(R.string.terminals_cancel)) }
            },
        )
    }
}

/** A host's terminals of one session ([session] null: of none). */
internal data class Group(
    val session: SessionSummary?,
    val terminals: List<Terminal>,
)

/**
 * [terminals] of [host], those of no session first, then each session's
 * under it, newest session first; one whose session the Inbox does not
 * list is the host's own.
 */
internal fun groups(
    terminals: List<Terminal>,
    host: String,
    inbox: List<SessionSummary>,
): List<Group> {
    val sessions = inbox.filter { it.host == host }.associateBy { it.id }
    val (owned, own) = terminals.partition { it.belongs?.session in sessions }
    val bySession =
        owned
            .groupBy { sessions.getValue(it.belongs!!.session) }
            .entries
            .sortedByDescending { it.key.updatedAtMs }
            .map { (session, terms) -> Group(session, terms) }
    return listOfNotNull(Group(null, own).takeIf { own.isNotEmpty() }) + bySession
}

/** A terminal the user asked to end, waiting for them to confirm. */
private data class Ending(
    val host: Host,
    val terminal: Terminal,
    val title: String,
    /** Asked of the host, not answered yet. */
    val ending: Boolean = false,
    /** Why the host did not end it. */
    val refused: String? = null,
)

@Composable
private fun TerminalRow(
    terminal: Terminal,
    title: String,
    onOpen: () -> Unit,
    onEnd: () -> Unit,
) {
    val ended = terminal.ended != null
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(enabled = !ended, onClick = onOpen)
            .padding(start = 16.dp, top = 12.dp, bottom = 12.dp, end = if (ended) 16.dp else 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        StatusDot(if (ended) Tokens.colors.idle else Tokens.colors.live)
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Text(
                title,
                style = MaterialTheme.typography.bodyLarge,
                color = if (ended) MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                listOf(program(terminal), terminal.cwd).filter { it.isNotEmpty() }.joinToString(" · "),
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
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (!ended) {
            var menu by remember { mutableStateOf(false) }
            Box {
                IconButton(onClick = { menu = true }) {
                    Icon(painterResource(Icons.drawable.ic_ellipsis_vertical), stringResource(R.string.terminals_more))
                }
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(
                        text = {
                            Text(
                                stringResource(R.string.terminals_end),
                                color = MaterialTheme.colorScheme.error,
                            )
                        },
                        leadingIcon = {
                            Icon(
                                painterResource(Icons.drawable.ic_power),
                                null,
                                tint = MaterialTheme.colorScheme.error,
                            )
                        },
                        onClick = {
                            menu = false
                            onEnd()
                        },
                    )
                }
            }
        }
    }
}

/** Starts a terminal: on which host, in which directory, running what. */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
private fun RunSheet(
    hosts: List<Host>,
    onDismiss: () -> Unit,
    run: suspend (host: String, cwd: String, argv: List<String>) -> Got<Int>,
    onStarted: (host: String, terminal: Int) -> Unit,
) {
    var host by remember { mutableStateOf(hosts.first()) }
    val cwd = rememberTextFieldState()
    val command = rememberTextFieldState()
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val dir = cwd.text.trim().toString()
    val argv =
        command.text
            .trim()
            .split(Regex("\\s+"))
            .filter { it.isNotEmpty() }
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberBottomSheetState(SheetValue.Hidden, setOf(SheetValue.Hidden, SheetValue.Expanded)),
    ) {
        Column(
            Modifier
                .padding(horizontal = 20.dp)
                .verticalScroll(rememberScrollState())
                .imePadding()
                .navigationBarsPadding(),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(stringResource(R.string.terminals_run), style = MaterialTheme.typography.titleLarge)
            if (hosts.size > 1) {
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (h in hosts) {
                        ChoicePill(h.label, h == host, onClick = {
                            host = h
                            error = null
                        })
                    }
                }
            }
            Field(
                cwd,
                stringResource(R.string.terminals_cwd),
                error = error != null,
                onEdit = { error = null },
                textStyle = CodeStyle,
                keyboardOptions = CodeKeyboard,
            )
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Field(
                    command,
                    stringResource(R.string.terminals_command),
                    onEdit = { error = null },
                    textStyle = CodeStyle,
                    keyboardOptions = CodeKeyboard,
                )
                Text(
                    stringResource(R.string.terminals_command_hint),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            error?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error) }
            Button(
                onClick = {
                    busy = true
                    error = null
                    scope.launch {
                        when (val started = run(host.id, dir, argv)) {
                            is Got.Ok -> onStarted(host.id, started.value)
                            is Got.Failed -> error = started.why
                        }
                        busy = false
                    }
                },
                enabled = !busy && dir.isNotEmpty() && argv.isNotEmpty(),
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(bottom = 16.dp),
            ) { Text(stringResource(R.string.terminals_start)) }
        }
    }
}

/**
 * What tells a host's terminals apart, in order: the name it was given, a
 * title the program set (not just its own name), the folder it runs in,
 * then the program. Titles still alike are numbered: `baya #1`, `baya #2`.
 */
internal fun titles(terminals: List<Terminal>): List<String> {
    val plain = terminals.map(::title)
    val alike = plain.groupingBy { it }.eachCount()
    val seen = HashMap<String, Int>()
    return plain.map { t ->
        if ((alike[t] ?: 0) < 2) {
            t
        } else {
            val n = (seen[t] ?: 0) + 1
            seen[t] = n
            "$t #$n"
        }
    }
}

private fun title(terminal: Terminal): String {
    terminal.name?.takeIf { it.isNotBlank() }?.let { return it }
    val program = program(terminal)
    val set = shortTitle(terminal.title).trim()
    if (set.isNotEmpty() && !set.equals(program, ignoreCase = true)) return set
    return folder(terminal.cwd).ifEmpty { program }
}

/** The program a terminal runs, by name: `pwsh`, not its path. */
internal fun program(terminal: Terminal): String =
    terminal.argv
        .firstOrNull()
        ?.substringAfterLast('\\')
        ?.substringAfterLast('/')
        ?.removeSuffix(".exe")
        ?.removeSuffix(".EXE")
        .orEmpty()

/** The last folder of a Windows or Unix path; a root stays itself: `C:\\`, `/`. */
internal fun folder(path: String): String {
    val trimmed = path.trimEnd('\\', '/')
    if (trimmed.isEmpty()) return path
    if (trimmed.length == 2 && trimmed[1] == ':') return path
    return trimmed.substringAfterLast('\\').substringAfterLast('/')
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
