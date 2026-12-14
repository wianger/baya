package dev.wianger.collie.feature.inbox

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import dev.wianger.collie.core.Closed
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Compared
import dev.wianger.collie.core.Liveness
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.RunDiff
import dev.wianger.collie.core.RunMember
import dev.wianger.collie.core.SessionSummary
import dev.wianger.collie.core.Stage
import dev.wianger.collie.core.Stop
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.BreathingDot
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.EmptyState
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.StatusDot
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/**
 * A parallel run: its prompt, and its members one above another, each with
 * how it stands, what it changed and the start of its last reply, to open
 * the one worth keeping.
 */
@OptIn(ExperimentalMaterial3Api::class)
/** How often a running run is compared again while it is shown. */
private const val COMPARE_EVERY_MS = 4_000L

@Composable
fun RunScreen(
    collie: Collie,
    host: String,
    run: String,
    onBack: () -> Unit,
    onOpen: (session: String) -> Unit,
    onChanges: (session: String) -> Unit,
) {
    val runs by collie.runs.collectAsStateWithLifecycle()
    val inbox by collie.inbox.collectAsStateWithLifecycle()
    val shown = runs.firstOrNull { it.host == host && it.id == run }
    val sessions =
        remember(inbox, shown) {
            inbox.filter { it.host == host && it.run?.run == run }.associateBy { it.id }
        }
    var compared by remember { mutableStateOf(emptyMap<Int, Compared>()) }
    var unread by remember { mutableStateOf<String?>(null) }
    val resources = LocalResources.current
    // Compared again when a member moves on (a stage, a turn ended) and, while one runs and this
    // is shown, every few seconds: one comparison at a time, the next asked for at most once.
    val refresh = remember { Channel<Unit>(Channel.CONFLATED) }
    val stages = shown?.members?.map { it.stage }
    val turns = sessions.values.map { it.endedTurn }
    LaunchedEffect(stages, turns) { refresh.trySend(Unit) }
    val running = sessions.values.any { it.runningTurn != null }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(running) {
        if (!running) return@LaunchedEffect
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) {
                delay(COMPARE_EVERY_MS)
                refresh.trySend(Unit)
            }
        }
    }
    LaunchedEffect(shown != null) {
        if (shown == null) return@LaunchedEffect
        for (asked in refresh) {
            when (val outcome = collie.runSummary(host, run)) {
                is Outcome.Summary -> {
                    compared = outcome.summary.members
                    unread = null
                }
                is Outcome.Refused -> unread = outcome.describe(resources)
                else -> {}
            }
        }
    }
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    var busy by remember { mutableStateOf(false) }

    fun act(call: suspend () -> Outcome) {
        busy = true
        scope.launch {
            val outcome = call()
            busy = false
            if (outcome is Outcome.Refused) snackbar.showSnackbar(outcome.describe(resources))
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        stringResource(R.string.run_title),
                        style = MaterialTheme.typography.titleMedium,
                    )
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(painterResource(Icons.drawable.ic_arrow_left), stringResource(R.string.run_back))
                    }
                },
                actions = {
                    when {
                        shown == null -> {}
                        // Nothing of it has a session: it can go.
                        shown.settled && shown.members.none { it.session in sessions } ->
                            TextButton(onClick = { act { collie.forgetRun(host, run) } }, enabled = !busy) {
                                Text(stringResource(R.string.run_forget))
                            }
                        !shown.settled && !shown.cancelled ->
                            TextButton(onClick = { act { collie.cancelRun(host, run) } }, enabled = !busy) {
                                Text(stringResource(R.string.run_cancel))
                            }
                    }
                },
                colors =
                    TopAppBarDefaults.topAppBarColors(
                        containerColor = MaterialTheme.colorScheme.background,
                        scrolledContainerColor = MaterialTheme.colorScheme.background,
                    ),
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
        containerColor = MaterialTheme.colorScheme.background,
    ) { padding ->
        Box(Modifier.padding(padding).fillMaxSize()) {
            if (shown == null) {
                // Forgotten, or its last member deleted.
                EmptyState(Icons.drawable.ic_git_fork, stringResource(R.string.run_gone))
                return@Box
            }
            LazyColumn(
                contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 24.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                item(key = "prompt") {
                    Column(Modifier.padding(horizontal = 4.dp)) {
                        Text(
                            shown.prompt,
                            style = MaterialTheme.typography.bodyLarge,
                            maxLines = 6,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            listOfNotNull(shown.repo, shown.branch, shown.base.take(SHORT_COMMIT)).joinToString(" · "),
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = JetBrainsMono,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.padding(top = 4.dp),
                        )
                        unread?.let {
                            Text(
                                it,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.error,
                                modifier = Modifier.padding(top = 4.dp),
                            )
                        }
                    }
                }
                items(shown.members, key = { it.ordinal }) { member ->
                    MemberCard(
                        member,
                        sessions[member.session],
                        compared[member.ordinal],
                        onOpen = { onOpen(member.session) },
                        onChanges = { onChanges(member.session) },
                        modifier = Modifier.animateItem(),
                    )
                }
            }
        }
    }
}

/** How much of a commit names it here. */
private const val SHORT_COMMIT = 10

/** One member: its agent and state, what it changed, and the start of its last reply. */
@Composable
private fun MemberCard(
    member: RunMember,
    session: SessionSummary?,
    compared: Compared?,
    onOpen: () -> Unit,
    onChanges: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = Tokens.colors
    // A member opens once it has a session the inbox knows.
    val opens = session != null
    Surface(
        shape = RoundedCornerShape(18.dp),
        color = colors.raised,
        modifier = modifier.fillMaxWidth(),
        onClick = onOpen,
        enabled = opens,
    ) {
        Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp).animateContentSize()) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(10.dp), contentAlignment = Alignment.Center) {
                    when {
                        member.stage is Stage.Failed -> StatusDot(MaterialTheme.colorScheme.error)
                        session?.runningTurn != null || member.stage == Stage.Started -> BreathingDot(colors.live)
                        session?.liveness == Liveness.Dead || member.stage == Stage.Cancelled ->
                            Box(Modifier.size(8.dp).border(1.5.dp, colors.idle, CircleShape))
                        else -> StatusDot(colors.idle)
                    }
                }
                Spacer(Modifier.width(10.dp))
                Text(
                    listOfNotNull(member.agent, member.mode).joinToString(" · "),
                    style = MaterialTheme.typography.titleSmall,
                    modifier = Modifier.weight(1f),
                )
                Text(
                    state(member, session, compared),
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            (member.stage as? Stage.Failed)?.let {
                Text(
                    it.why,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = 6.dp),
                )
            }
            compared?.let { Diff(it, onChanges) }
            compared?.reply?.let { reply ->
                Text(
                    if (compared.replyCut) "$reply…" else reply,
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier =
                        Modifier
                            .padding(top = 8.dp)
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(10.dp))
                            .background(colors.inset)
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                )
            }
        }
    }
}

/** What a member changed, opening onto its changes; or why it can't be told. */
@Composable
private fun Diff(
    compared: Compared,
    onChanges: () -> Unit,
) {
    val colors = Tokens.colors
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        Modifier
            .padding(top = 8.dp)
            .clip(RoundedCornerShape(8.dp))
            .then(if (compared.changes is RunDiff.Totals) Modifier.clickableRow(onChanges) else Modifier),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        when (val diff = compared.changes) {
            is RunDiff.Totals ->
                if (diff.files == 0) {
                    Text(stringResource(R.string.run_no_changes), style = CodeStyle, color = muted)
                } else {
                    Text("+${diff.added}", style = CodeStyle, color = colors.added)
                    Text(" −${diff.removed}", style = CodeStyle, color = colors.removed)
                    Text(
                        " " + pluralStringResource(R.plurals.run_files, diff.files, diff.files),
                        style = CodeStyle,
                        color = muted,
                    )
                    Icon(
                        painterResource(Icons.drawable.ic_chevron_right),
                        null,
                        Modifier.size(14.dp),
                        tint = muted,
                    )
                }
            RunDiff.Discarded -> Text(stringResource(R.string.run_discarded), style = CodeStyle, color = muted)
            is RunDiff.Unreadable -> Text(diff.why, style = CodeStyle, color = MaterialTheme.colorScheme.error)
        }
    }
}

private fun Modifier.clickableRow(onClick: () -> Unit) = clickable(onClick = onClick).padding(vertical = 2.dp)

/** A member's state in a word or two. */
@Composable
private fun state(
    member: RunMember,
    session: SessionSummary?,
    compared: Compared?,
): String =
    when (val stage = member.stage) {
        Stage.Waiting -> stringResource(R.string.run_waiting)
        Stage.Started -> stringResource(R.string.run_starting)
        Stage.Cancelled -> stringResource(R.string.run_cancelled)
        is Stage.Failed -> stringResource(R.string.run_failed)
        Stage.Prompted ->
            when {
                compared?.closed is Closed.Landed -> stringResource(R.string.run_landed)
                compared?.closed is Closed.Discarded -> stringResource(R.string.run_discarded_state)
                session?.runningTurn != null -> stringResource(R.string.inbox_running)
                session?.liveness == Liveness.Dead -> stringResource(R.string.inbox_ended)
                compared?.stop is Stop.Error -> stringResource(R.string.run_errored)
                compared?.stop != null -> stringResource(R.string.run_done)
                else -> stringResource(R.string.inbox_idle)
            }
    }
