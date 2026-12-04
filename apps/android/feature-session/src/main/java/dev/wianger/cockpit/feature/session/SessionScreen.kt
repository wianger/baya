package dev.wianger.cockpit.feature.session

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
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
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.InputChip
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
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
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.wianger.cockpit.core.ChoiceKind
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Phase
import dev.wianger.cockpit.core.SessionState
import dev.wianger.cockpit.core.Stop
import dev.wianger.cockpit.ui.ApprovalCard
import dev.wianger.cockpit.ui.ChoiceButton
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.launch
import dev.wianger.cockpit.ui.R as Icons

/** One session: its timeline, what it asks, and the composer. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SessionScreen(
    cockpit: Cockpit,
    host: String,
    session: String,
    onBack: () -> Unit,
) {
    val model = viewModel(key = "$host/$session") { SessionViewModel(cockpit, host, session) }
    val state by model.state.collectAsStateWithLifecycle()
    val pending by model.pending.collectAsStateWithLifecycle()
    val busy by model.busy.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    var menu by remember { mutableStateOf(false) }
    var confirmDelete by remember { mutableStateOf(false) }
    var settings by remember { mutableStateOf(false) }
    val messages = noticeTexts()
    LaunchedEffect(model) {
        model.notice.collect { notice ->
            if (notice == Notice.Deleted) onBack() else snackbar.showSnackbar(messages(notice))
        }
    }

    Scaffold(
        topBar = {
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
                            listOfNotNull(phase(state), modeName(state.config)).joinToString(" · "),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(painterResource(Icons.drawable.ic_arrow_left), stringResource(R.string.session_back))
                    }
                },
                actions = {
                    IconButton(onClick = { menu = true }) {
                        Icon(
                            painterResource(Icons.drawable.ic_ellipsis_vertical),
                            stringResource(R.string.session_more),
                        )
                    }
                    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                        val live = state.phase == Phase.Live
                        if (live && state.config.isNotEmpty()) {
                            DropdownMenuItem(text = { Text(stringResource(R.string.session_settings)) }, onClick = {
                                menu = false
                                settings = true
                            })
                        }
                        if (live) {
                            DropdownMenuItem(text = { Text(stringResource(R.string.session_abort)) }, onClick = {
                                menu = false
                                model.abort()
                            })
                            DropdownMenuItem(text = { Text(stringResource(R.string.session_shut_down)) }, onClick = {
                                menu = false
                                model.shutDown()
                            })
                        }
                        if (state.phase == Phase.Settled) {
                            DropdownMenuItem(text = { Text(stringResource(R.string.session_resume)) }, onClick = {
                                menu = false
                                model.resume()
                            })
                            DropdownMenuItem(text = { Text(stringResource(R.string.session_delete)) }, onClick = {
                                menu = false
                                confirmDelete = true
                            })
                        }
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        // Index 0 is the newest entry (the list is reversed). The list keeps
        // whatever item is in view when entries arrive, so while the user is
        // at the newest one it is followed by hand; scrolling away stops that
        // until they come back or send.
        val hosts by cockpit.hosts.collectAsStateWithLifecycle()
        val devices = remember(hosts) { Devices(hosts.me, hosts.hosts.associate { it.id to it.label }) }
        val list = rememberLazyListState()
        val scope = rememberCoroutineScope()
        var follow by remember { mutableStateOf(true) }
        LaunchedEffect(list) {
            snapshotFlow { list.isScrollInProgress }.filter { !it }.collect {
                follow = list.firstVisibleItemIndex == 0
            }
        }
        val newest = state.queued.lastOrNull()?.id to state.timeline.lastOrNull()?.key
        LaunchedEffect(newest) { if (follow) list.animateScrollToItem(0) }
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
            Banner(state, onResume = model::resume)
            LazyColumn(
                Modifier.weight(1f).windowInsetsPadding(sides()),
                state = list,
                reverseLayout = true,
                contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                items(state.queued.asReversed(), key = { "q:${it.id}" }) { queued ->
                    Surface(
                        color = MaterialTheme.colorScheme.surfaceContainerHigh,
                        shape = MaterialTheme.shapes.medium,
                    ) {
                        Column(Modifier.padding(10.dp)) {
                            Text(
                                stringResource(R.string.session_queued, queued.turn),
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Blocks(queued.blocks, cockpit)
                        }
                    }
                }
                items(state.timeline.asReversed(), key = { it.key }) { row ->
                    TimelineEntry(row.entry, cockpit, state.terminals, devices)
                }
            }
            for (approval in state.approvals) {
                ApprovalCard(
                    title = approval.title,
                    summary = approval.summary,
                    command = approval.command,
                    cwd = approval.cwd,
                    origin = null,
                    choices =
                        approval.choices.map {
                            ChoiceButton(
                                it.id,
                                it.label,
                                it.kind == ChoiceKind.RejectOnce || it.kind == ChoiceKind.RejectAlways,
                            )
                        },
                    busy = approval.requestId in busy,
                    onChoose = { model.resolve(approval, it) },
                    modifier = Modifier.windowInsetsPadding(sides()).padding(horizontal = 12.dp, vertical = 4.dp),
                )
            }
            if (state.phase == Phase.Live) {
                Composer(model, state, pending, SessionViewModel.SEND in busy) {
                    follow = true
                    scope.launch { list.animateScrollToItem(0) }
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
    if (confirmDelete) {
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text(stringResource(R.string.session_delete_title)) },
            text = { Text(stringResource(R.string.session_delete_text)) },
            confirmButton = {
                TextButton(onClick = {
                    confirmDelete = false
                    model.delete()
                }) { Text(stringResource(R.string.session_delete)) }
            },
            dismissButton = {
                TextButton(
                    onClick = { confirmDelete = false },
                ) { Text(stringResource(R.string.session_keep)) }
            },
        )
    }
}

@Composable
private fun noticeTexts(): (Notice) -> String {
    val stale = stringResource(R.string.session_stale)
    val refused = stringResource(R.string.session_refused)
    val tooLarge = stringResource(R.string.session_too_large)
    return { notice ->
        when (notice) {
            Notice.Stale -> stale
            is Notice.Refused -> refused.format(notice.reason)
            is Notice.TooLarge -> tooLarge.format(notice.name)
            Notice.Deleted -> ""
        }
    }
}

@Composable
private fun phase(state: SessionState): String =
    when (val phase = state.phase) {
        Phase.Loading -> stringResource(R.string.phase_loading)
        Phase.Syncing -> stringResource(R.string.phase_syncing)
        Phase.Live ->
            state.runningTurn?.let { stringResource(R.string.phase_running, it) }
                ?: stop(state.lastStop)?.let { stringResource(R.string.phase_stopped, it) }
                ?: stringResource(R.string.phase_idle)
        Phase.Settled -> stringResource(R.string.phase_settled)
        Phase.Offline -> stringResource(R.string.phase_offline)
        Phase.Gone -> stringResource(R.string.phase_gone)
        is Phase.Failed -> stringResource(R.string.phase_failed, phase.why)
    }

@Composable
private fun Banner(
    state: SessionState,
    onResume: () -> Unit,
) {
    val (text, action) =
        when (val phase = state.phase) {
            Phase.Offline -> stringResource(R.string.banner_offline) to null
            Phase.Settled -> stringResource(R.string.banner_settled) to stringResource(R.string.session_resume)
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
            action?.let { TextButton(onClick = onResume) { Text(it) } }
        }
    }
}

@Composable
private fun Composer(
    model: SessionViewModel,
    state: SessionState,
    pending: List<Pending>,
    sending: Boolean,
    onSent: () -> Unit,
) {
    val resolver = LocalContext.current.contentResolver
    var text by rememberSaveable { mutableStateOf("") }
    var attach by remember { mutableStateOf(false) }
    val images =
        rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia()) { uris ->
            uris.forEach { model.attach(resolver, it) }
        }
    val files =
        rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
            uris.forEach { model.attach(resolver, it) }
        }
    val running = state.runningTurn != null
    val ready = pending.all { it.uploaded != null } && (text.isNotBlank() || pending.isNotEmpty()) && !sending

    fun send(steer: Boolean) {
        if (model.send(text, steer)) {
            text = ""
            onSent()
        }
    }
    Surface(tonalElevation = 2.dp) {
        Column(Modifier.windowInsetsPadding(sides()).padding(horizontal = 8.dp, vertical = 6.dp)) {
            if (pending.isNotEmpty()) {
                LazyRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    contentPadding = PaddingValues(horizontal = 4.dp),
                ) {
                    items(pending, key = { it.key }) { file ->
                        InputChip(
                            selected = false,
                            onClick = { model.drop(file.key) },
                            label = {
                                Text(
                                    when {
                                        file.failed != null ->
                                            stringResource(
                                                R.string.composer_upload_failed,
                                                file.name,
                                            )
                                        file.uploaded == null -> stringResource(R.string.composer_uploading, file.name)
                                        else -> file.name
                                    },
                                    maxLines = 1,
                                )
                            },
                            trailingIcon = {
                                Icon(
                                    painterResource(Icons.drawable.ic_x),
                                    stringResource(R.string.composer_remove),
                                    Modifier.size(16.dp),
                                )
                            },
                        )
                    }
                }
            }
            Row(verticalAlignment = Alignment.Bottom) {
                IconButton(onClick = { attach = true }) {
                    Icon(painterResource(Icons.drawable.ic_paperclip), stringResource(R.string.composer_attach))
                    DropdownMenu(expanded = attach, onDismissRequest = { attach = false }) {
                        DropdownMenuItem(text = { Text(stringResource(R.string.composer_images)) }, onClick = {
                            attach = false
                            images.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                        })
                        DropdownMenuItem(text = { Text(stringResource(R.string.composer_files)) }, onClick = {
                            attach = false
                            files.launch(arrayOf("*/*"))
                        })
                    }
                }
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it },
                    placeholder = {
                        Text(
                            if (running) {
                                stringResource(R.string.composer_steer_hint, state.runningTurn ?: 0)
                            } else {
                                stringResource(R.string.composer_hint)
                            },
                        )
                    },
                    maxLines = 6,
                    modifier = Modifier.weight(1f),
                )
                if (running) {
                    IconButton(onClick = model::cancel) {
                        Icon(painterResource(Icons.drawable.ic_square), stringResource(R.string.composer_stop))
                    }
                }
                FilledIconButton(onClick = { send(steer = running) }, enabled = ready) {
                    Icon(
                        painterResource(Icons.drawable.ic_send),
                        stringResource(if (running) R.string.composer_steer else R.string.composer_send),
                    )
                }
            }
            if (running && ready) {
                TextButton(onClick = { send(steer = false) }, modifier = Modifier.align(Alignment.End)) {
                    Text(stringResource(R.string.composer_queue))
                }
            }
        }
    }
}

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
