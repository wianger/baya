package dev.wianger.collie.feature.session

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.wianger.collie.core.Closed
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.FileSource
import dev.wianger.collie.core.Phase
import dev.wianger.collie.core.Role
import dev.wianger.collie.core.SessionState
import dev.wianger.collie.core.Stop
import dev.wianger.collie.core.ToolOutput
import dev.wianger.collie.core.WorkspaceMode
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.WaitingDots
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** One session: its timeline, what it asks, and the composer. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SessionScreen(
    collie: Collie,
    host: String,
    session: String,
    onBack: () -> Unit,
    onOpen: (host: String, session: String) -> Unit,
    onChanges: () -> Unit,
    onView: (FileSource, line: Int?) -> Unit,
    onTerminal: (host: String, terminal: Int) -> Unit,
) {
    val model = viewModel(key = "$host/$session") { SessionViewModel(collie, host, session) }
    val state by model.state.collectAsStateWithLifecycle()
    val pending by model.pending.collectAsStateWithLifecycle()
    val busy by model.busy.collectAsStateWithLifecycle()
    val answers by model.answers.collectAsStateWithLifecycle()
    // Only what this screen names, so another host's round trip or another
    // session's news does not redraw it.
    val names by remember(collie, host, session) {
        combine(collie.hosts, collie.inbox) { hosts, inbox ->
            val here = inbox.firstOrNull { it.host == host && it.id == session }
            Names(
                host = hosts.hosts.firstOrNull { it.id == host }?.label,
                agent = here?.agent,
                devices = Devices(hosts.me, hosts.hosts.associate { it.id to it.label }),
                snapshot = here?.workspaceMode == WorkspaceMode.Snapshot,
            )
        }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(Names())
    val hostLabel = names.host
    val agent = names.agent
    val list = rememberLazyListState()
    val snackbar = remember { SnackbarHostState() }
    var menu by remember { mutableStateOf(false) }
    var confirmDelete by remember { mutableStateOf(false) }
    var choosing by remember { mutableStateOf<List<Int>?>(null) }
    var undeleted by remember { mutableStateOf<List<String>?>(null) }
    // The host's terminals, followed while this screen shows: where its shell is.
    val listed by remember(collie, host) {
        collie.terminals.map { it[host] }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(null)
    DisposableEffect(collie, host) {
        collie.followTerminals(host)
        onDispose { collie.unfollowTerminals(host) }
    }
    var confirmAbort by remember { mutableStateOf(false) }
    var settings by remember { mutableStateOf(false) }
    val messages = noticeTexts()
    val unavailable = stringResource(R.string.shell_unavailable_why)
    val barScope = rememberCoroutineScope()
    LaunchedEffect(model) {
        model.notice.collect { notice ->
            when (notice) {
                // What could not be stopped is said before leaving.
                is Notice.Deleted -> if (notice.failed.isEmpty()) onBack() else undeleted = notice.failed
                is Notice.Started -> onOpen(host, notice.session)
                is Notice.ShellOpened -> onTerminal(host, notice.terminal)
                is Notice.ChooseShell -> choosing = notice.terminals
                else -> snackbar.showSnackbar(messages(notice))
            }
        }
    }

    val more by remember { derivedStateOf { list.canScrollForward } }
    val hairline by animateFloatAsState(if (more) 1f else 0f, tween(160), label = "hairline")
    CompositionLocalProvider(LocalOpenFile provides onView) {
        Scaffold(
            topBar = {
                Column {
                    TopAppBar(
                        title = {
                            Column {
                                Text(
                                    state.title ?: stringResource(R.string.session_untitled),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    style = MaterialTheme.typography.titleMedium,
                                )
                                Text(
                                    listOfNotNull(hostLabel, agent, phase(state)).joinToString(" · "),
                                    style = MaterialTheme.typography.labelMedium,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        },
                        navigationIcon = {
                            IconButton(onClick = onBack) {
                                Icon(
                                    painterResource(Icons.drawable.ic_arrow_left),
                                    stringResource(R.string.session_back),
                                )
                            }
                        },
                        actions = {
                            val offered =
                                !names.snapshot &&
                                    state.closed == null &&
                                    (state.phase == Phase.Live || state.phase == Phase.Settled)
                            ShellAction(
                                shellState(offered, listed, session, SessionViewModel.SHELL in busy),
                                onShow = { onTerminal(host, it) },
                                onOpen = model::openShell,
                                onChoose = { choosing = it },
                                onUnavailable = { why ->
                                    barScope.launch { snackbar.showSnackbar(unavailable.format(why)) }
                                },
                            )
                            // Only live and settled sessions have anything to offer.
                            if (state.phase == Phase.Live || state.phase == Phase.Settled) {
                                IconButton(onClick = { menu = true }) {
                                    Icon(
                                        painterResource(Icons.drawable.ic_ellipsis_vertical),
                                        stringResource(R.string.session_more),
                                    )
                                }
                            }
                            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                                val live = state.phase == Phase.Live
                                // A discarded worktree took its changes with it.
                                if (state.closed !is Closed.Discarded) {
                                    DropdownMenuItem(text = {
                                        Text(
                                            stringResource(R.string.session_changes),
                                        )
                                    }, onClick = {
                                        menu = false
                                        onChanges()
                                    })
                                }
                                if (live && state.config.isNotEmpty()) {
                                    DropdownMenuItem(text = {
                                        Text(
                                            stringResource(R.string.session_settings),
                                        )
                                    }, onClick = {
                                        menu = false
                                        settings = true
                                    })
                                }
                                if (live) {
                                    DropdownMenuItem(text = {
                                        Text(
                                            stringResource(R.string.session_abort),
                                        )
                                    }, onClick = {
                                        menu = false
                                        // Dropping queued prompts cannot be undone: asked first.
                                        // With none queued it only stops the turn.
                                        if (state.queued.isEmpty()) model.abort() else confirmAbort = true
                                    })
                                    DropdownMenuItem(text = {
                                        Text(
                                            stringResource(R.string.session_shut_down),
                                        )
                                    }, onClick = {
                                        menu = false
                                        model.shutDown()
                                    })
                                }
                                if (state.phase == Phase.Settled) {
                                    // A closed session never runs again.
                                    if (state.closed == null) {
                                        DropdownMenuItem(text = {
                                            Text(
                                                stringResource(R.string.session_resume),
                                            )
                                        }, onClick = {
                                            menu = false
                                            model.resume()
                                        })
                                    }
                                    DropdownMenuItem(text = {
                                        Text(
                                            stringResource(R.string.session_delete),
                                        )
                                    }, onClick = {
                                        menu = false
                                        confirmDelete = true
                                    })
                                }
                            }
                        },
                        colors =
                            TopAppBarDefaults.topAppBarColors(
                                containerColor = MaterialTheme.colorScheme.background,
                                scrolledContainerColor = MaterialTheme.colorScheme.background,
                            ),
                    )
                    HorizontalDivider(
                        Modifier.graphicsLayer { alpha = hairline },
                        color = MaterialTheme.colorScheme.outlineVariant,
                    )
                }
            },
            containerColor = MaterialTheme.colorScheme.background,
            snackbarHost = { SnackbarHost(snackbar) },
        ) { padding ->
            // Index 0 is the newest entry (the list is reversed). The list keeps
            // whatever item is in view when entries arrive, so while the user is
            // at the newest one it is followed by hand; scrolling away stops that
            // until they come back or send.
            val devices = names.devices
            val scope = rememberCoroutineScope()
            val nearNewest = with(LocalDensity.current) { 24.dp.roundToPx() }
            val atNewest by remember {
                derivedStateOf { list.firstVisibleItemIndex == 0 && list.firstVisibleItemScrollOffset < nearNewest }
            }
            var follow by remember { mutableStateOf(true) }
            LaunchedEffect(list) {
                snapshotFlow { list.isScrollInProgress }.filter { !it }.collect { follow = atNewest }
            }
            val running = state.runningTurn != null
            val shown =
                remember(state.timeline, state.approvals.size, running) {
                    fold(state.timeline, asking = state.approvals.size, running = running)
                }
            // Sent, and the agent has said nothing yet.
            val waiting = running && (state.timeline.lastOrNull()?.entry as? Entry.Message)?.role == Role.User
            val newest = Triple(state.queued.lastOrNull()?.id, state.timeline.lastOrNull()?.key, waiting)
            LaunchedEffect(newest) { if (follow) list.animateScrollToItem(0) }

            fun toNewest() {
                follow = true
                scope.launch { list.animateScrollToItem(0) }
            }
            // Backgrounds reach both edges; content keeps clear of a side
            // cutout or navigation bar, as in landscape.
            Column(
                Modifier
                    .padding(top = padding.calculateTopPadding(), bottom = padding.calculateBottomPadding())
                    .fillMaxSize()
                    .imePadding(),
            ) {
                if (state.phase == Phase.Loading ||
                    state.phase == Phase.Syncing
                ) {
                    LinearProgressIndicator(Modifier.fillMaxWidth())
                }
                Banner(state, onResume = model::resume, onStartHere = model::startHere)
                Box(Modifier.weight(1f)) {
                    // Index 0 is the newest entry (the list is reversed). The list
                    // keeps whatever item is in view when entries arrive, so while
                    // the user is at the newest one it is followed by hand;
                    // scrolling away stops that until they come back or send.
                    LazyColumn(
                        Modifier.fillMaxSize().windowInsetsPadding(sides()),
                        state = list,
                        reverseLayout = true,
                        contentPadding = PaddingValues(horizontal = 20.dp, vertical = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        items(state.queued.asReversed(), key = { "q:${it.id}" }) { queued ->
                            Surface(
                                color = MaterialTheme.colorScheme.surfaceContainerHigh,
                                shape = MaterialTheme.shapes.medium,
                                modifier = Modifier.animateItem(fadeInSpec = fadeIn, placementSpec = null),
                            ) {
                                Column(Modifier.padding(10.dp)) {
                                    Text(
                                        stringResource(R.string.session_queued, queued.turn),
                                        style = MaterialTheme.typography.labelSmall,
                                    )
                                    Blocks(queued.blocks, collie)
                                }
                            }
                        }
                        if (waiting) {
                            item(key = "waiting") {
                                WaitingDots(
                                    Modifier
                                        .padding(vertical = 6.dp)
                                        .animateItem(fadeInSpec = fadeIn, placementSpec = null, fadeOutSpec = fadeOut),
                                )
                            }
                        }
                        val growing = if (running) state.timeline.lastOrNull()?.key else null
                        items(shown.asReversed(), key = { it.key }) { row ->
                            ShownEntry(
                                row,
                                collie,
                                remember(row, state.terminals) { RowTerminals(terminalsOf(row, state.terminals)) },
                                devices,
                                Modifier.animateItem(fadeInSpec = fadeIn, placementSpec = null, fadeOutSpec = fadeOut),
                                // The newest entry of a running turn may still be streaming.
                                streaming = row.key == growing,
                            )
                        }
                    }
                    Latest(
                        // Not while following: an entry arriving moves the list a frame before it is followed.
                        visible = !follow && !atNewest,
                        streaming = state.runningTurn != null,
                        onClick = ::toNewest,
                        modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 12.dp),
                    )
                }
                if (state.phase == Phase.Live) {
                    Dock(
                        model = model,
                        state = state,
                        pending = pending,
                        answers = answers,
                        sending = SessionViewModel.SEND in busy,
                        agent = agent,
                        onSettings = { settings = true }.takeIf { state.config.isNotEmpty() },
                        onSent = ::toNewest,
                        modifier =
                            Modifier
                                .windowInsetsPadding(sides())
                                .padding(start = 12.dp, end = 12.dp, top = 4.dp, bottom = 8.dp),
                    )
                }
            }
        }
    }
    if (settings && state.phase == Phase.Live) {
        SettingsSheet(
            config = state.config,
            busy = busy,
            onChoice = model::setChoice,
            onSwitch = model::setSwitch,
            onDismiss = { settings = false },
        )
    }
    if (confirmAbort) {
        val queued = state.queued.size
        AlertDialog(
            onDismissRequest = { confirmAbort = false },
            title = { Text(pluralStringResource(R.plurals.session_abort_title, queued, queued)) },
            text = { Text(stringResource(R.string.session_abort_text)) },
            confirmButton = {
                TextButton(onClick = {
                    confirmAbort = false
                    model.abort()
                }) { Text(stringResource(R.string.session_abort_confirm)) }
            },
            dismissButton = {
                TextButton(
                    onClick = { confirmAbort = false },
                ) { Text(stringResource(R.string.session_keep)) }
            },
        )
    }
    if (confirmDelete) {
        // The shells shown, by their starts: one started since is kept, never stopped unseen.
        val shells = liveShells(listed, session)
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text(stringResource(R.string.session_delete_title)) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(stringResource(R.string.session_delete_text))
                    if (shells.isNotEmpty()) {
                        Text(
                            pluralStringResource(
                                R.plurals.session_delete_shells,
                                shells.size,
                                shells.joinToString { "#${it.id} ${it.cwd}" },
                            ),
                        )
                    }
                }
            },
            confirmButton = {
                Row {
                    if (shells.isNotEmpty()) {
                        TextButton(onClick = {
                            confirmDelete = false
                            model.delete(shells.mapNotNull { it.belongs?.shell })
                        }) {
                            Text(
                                stringResource(R.string.session_delete_stop),
                                color = MaterialTheme.colorScheme.error,
                            )
                        }
                    }
                    TextButton(onClick = {
                        confirmDelete = false
                        model.delete(emptyList())
                    }) {
                        Text(
                            stringResource(
                                if (shells.isEmpty()) R.string.session_delete else R.string.session_delete_keep,
                            ),
                        )
                    }
                }
            },
            dismissButton = {
                TextButton(
                    onClick = { confirmDelete = false },
                ) { Text(stringResource(R.string.session_keep)) }
            },
        )
    }
    choosing?.let { ids ->
        ChooseShell(
            terminals = listed?.terminals.orEmpty().filter { it.id in ids },
            onPick = {
                choosing = null
                onTerminal(host, it)
            },
            onDismiss = { choosing = null },
        )
    }
    undeleted?.let { failed ->
        AlertDialog(
            onDismissRequest = onBack,
            title = { Text(stringResource(R.string.session_deleted_title)) },
            text = { Text(stringResource(R.string.session_deleted_failed, failed.joinToString("\n"))) },
            confirmButton = { TextButton(onClick = onBack) { Text(stringResource(R.string.session_deleted_ok)) } },
        )
    }
}

/** What the screen names: its host, its agent, and the devices that decide. */
@Immutable
private data class Names(
    val host: String? = null,
    val agent: String? = null,
    val devices: Devices = Devices(null, emptyMap()),
    /** A snapshot is the run's copy: no shell is opened in it. */
    val snapshot: Boolean = false,
)

/** The terminals [shown] runs, and no others: a row redraws only when its own output moves. */
private fun terminalsOf(
    shown: Shown,
    terminals: Map<String, Entry.Command>,
): Map<String, Entry.Command> {
    val calls =
        when (shown) {
            is Shown.Run -> shown.calls
            is Shown.Single -> listOfNotNull(shown.row.entry as? Entry.ToolCall)
            is Shown.Settled -> emptyList()
        }
    val ids = calls.flatMap { call -> call.output.mapNotNull { (it as? ToolOutput.Terminal)?.id } }
    return if (ids.isEmpty()) emptyMap() else terminals.filterKeys { it in ids }
}

private val fadeIn = tween<Float>(CollieMotion.FADE_STANDARD_MS)
private val fadeOut = tween<Float>(CollieMotion.FADE_FAST_MS)

/** Back to the newest entry, offered once the user scrolls away from it. */
@Composable
private fun Latest(
    visible: Boolean,
    streaming: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    AnimatedVisibility(
        visible = visible,
        enter = slideInVertically(CollieMotion.snappy()) { it / 2 } + fadeIn(tween(140)),
        exit = slideOutVertically(CollieMotion.snappy()) { it / 2 } + fadeOut(tween(CollieMotion.FADE_FAST_MS)),
        modifier = modifier,
    ) {
        Surface(
            onClick = onClick,
            shape = CircleShape,
            color = Tokens.colors.raised,
            shadowElevation = 3.dp,
        ) {
            Row(
                Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(painterResource(Icons.drawable.ic_arrow_down), null, Modifier.size(16.dp))
                Spacer(Modifier.width(6.dp))
                Text(
                    stringResource(if (streaming) R.string.session_new_output else R.string.session_latest),
                    style = MaterialTheme.typography.labelLarge,
                )
            }
        }
    }
}

@Composable
private fun noticeTexts(): (Notice) -> String {
    val stale = stringResource(R.string.session_stale)
    val starting = stringResource(R.string.shell_still_starting)
    val failed = stringResource(R.string.shell_failed)
    val refused = stringResource(R.string.session_refused)
    val tooLarge = stringResource(R.string.session_too_large)
    val resources = LocalResources.current
    return { notice ->
        when (notice) {
            Notice.Stale -> stale
            is Notice.Refused -> refused.format(notice.refused.describe(resources))
            is Notice.TooLarge -> tooLarge.format(notice.name)
            Notice.ShellStarting -> starting
            is Notice.ShellFailed -> failed.format(notice.why)
            is Notice.Deleted, is Notice.Started, is Notice.ShellOpened, is Notice.ChooseShell -> ""
        }
    }
}

@Composable
private fun phase(state: SessionState): String? =
    when (val phase = state.phase) {
        Phase.Loading -> stringResource(R.string.phase_loading)
        Phase.Syncing -> stringResource(R.string.phase_syncing)
        Phase.Live ->
            state.runningTurn?.let { stringResource(R.string.phase_running, it) }
                ?: stop(state.lastStop)
        Phase.Settled ->
            when (state.closed) {
                is Closed.Landed -> stringResource(R.string.phase_landed)
                is Closed.Discarded -> stringResource(R.string.phase_discarded)
                null -> stringResource(R.string.phase_settled)
            }
        Phase.Offline -> stringResource(R.string.phase_offline)
        Phase.Gone -> stringResource(R.string.phase_gone)
        is Phase.Failed -> stringResource(R.string.phase_failed, phase.why)
    }

@Composable
private fun Banner(
    state: SessionState,
    onResume: () -> Unit,
    onStartHere: () -> Unit,
) {
    val unopened = state.unopened
    val closed = state.closed
    val (text, action) =
        when (val phase = state.phase) {
            Phase.Offline -> stringResource(R.string.banner_offline) to null
            // The worker stopped because the agent would not reopen its
            // session: gone for good, a new session goes on.
            Phase.Settled ->
                when {
                    // How it ended for good comes before why it last would not open.
                    closed is Closed.Landed ->
                        stringResource(R.string.banner_landed, closed.into, closed.commit.take(SHORT_COMMIT)) to null
                    closed is Closed.Discarded -> stringResource(R.string.banner_discarded) to null
                    unopened?.gone == true ->
                        stringResource(R.string.banner_unopened_gone) to stringResource(R.string.session_start_here)
                    unopened != null ->
                        stringResource(R.string.banner_unopened) to stringResource(R.string.session_resume)
                    else -> stringResource(R.string.banner_settled) to stringResource(R.string.session_resume)
                }
            Phase.Gone -> stringResource(R.string.banner_gone) to null
            is Phase.Failed -> stringResource(R.string.phase_failed, phase.why) to null
            else -> return
        }
    Surface(color = MaterialTheme.colorScheme.secondaryContainer, modifier = Modifier.fillMaxWidth()) {
        Row(
            Modifier.windowInsetsPadding(sides()).padding(horizontal = 16.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(text, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
            action?.let {
                TextButton(onClick = if (unopened?.gone == true) onStartHere else onResume) { Text(it) }
            }
        }
    }
}

/** How much of a commit ID is shown. */
private const val SHORT_COMMIT = 7

/** Why the last turn ended, when that is worth saying: not for an ordinary end. */
@Composable
private fun stop(stop: Stop?): String? =
    when (stop) {
        null, Stop.EndTurn -> null
        Stop.MaxTokens -> stringResource(R.string.stop_max_tokens)
        Stop.MaxTurnRequests -> stringResource(R.string.stop_max_turn_requests)
        Stop.Refusal -> stringResource(R.string.stop_refusal)
        Stop.Cancelled -> stringResource(R.string.stop_cancelled)
        is Stop.Error ->
            stop.why?.let { stringResource(R.string.stop_error_why, it) }
                ?: stringResource(R.string.stop_error)
        is Stop.Other -> stop.reason
    }

/** The side insets content keeps clear of: a cutout or navigation bar. */
@Composable
private fun sides(): WindowInsets =
    WindowInsets.displayCutout.union(WindowInsets.navigationBars).only(WindowInsetsSides.Horizontal)
