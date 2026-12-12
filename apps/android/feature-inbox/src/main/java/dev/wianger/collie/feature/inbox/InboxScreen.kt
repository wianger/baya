package dev.wianger.collie.feature.inbox

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawOutline
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Approval
import dev.wianger.collie.core.Choice
import dev.wianger.collie.core.ChoiceKind
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.Liveness
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.Path
import dev.wianger.collie.core.SearchHit
import dev.wianger.collie.core.SessionSummary
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.BreathingDot
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.EmptyState
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.RollingNumber
import dev.wianger.collie.ui.SegmentedPill
import dev.wianger.collie.ui.Shimmer
import dev.wianger.collie.ui.StatusDot
import dev.wianger.collie.ui.ago
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** Every host's sessions and what waits on the user, approvals first. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun InboxScreen(
    collie: Collie,
    onOpen: (host: String, session: String) -> Unit,
) {
    val live by collie.inbox.collectAsStateWithLifecycle()
    val approvals by collie.approvals.collectAsStateWithLifecycle()
    val hosts by collie.hosts.collectAsStateWithLifecycle()
    val list = rememberLazyListState()
    // Rows wait for the thumb to leave the list before they reorder under it.
    var sessions by remember { mutableStateOf(live) }
    LaunchedEffect(live) {
        snapshotFlow { list.isScrollInProgress }.first { !it }
        sessions = live
    }
    val labels = remember(hosts.hosts) { hosts.hosts.associate { it.id to it.label } }
    val byId = remember(sessions) { sessions.associateBy { it.host to it.id } }
    val groups =
        remember(sessions, hosts.hosts, labels) {
            hostsOf(sessions, hosts.hosts, labels).map { heading ->
                heading to sessions.filter { it.host == heading.id }
            }
        }
    val waitingBy = remember(approvals) { approvals.groupingBy { it.host }.eachCount() }
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    var answers by remember { mutableStateOf(emptyMap<Pair<String, String>, Quick>()) }
    var searching by remember { mutableStateOf(false) }
    val search = remember { SearchState() }
    var creating by remember { mutableStateOf(false) }
    var recent by rememberSaveable { mutableStateOf(false) }
    val stale = stringResource(R.string.inbox_stale)
    val refused = stringResource(R.string.inbox_refused)
    val resources = LocalResources.current
    val haptics = LocalHapticFeedback.current

    fun decide(
        approval: Approval,
        choice: String,
    ) {
        val key = approval.host to approval.requestId
        // Answers to approvals that have gone are of no more use.
        val open = approvals.map { it.host to it.requestId }.toSet()
        answers = answers.filterKeys { it in open } + (key to Quick.Sending(choice))
        scope.launch {
            val outcome = collie.resolve(approval, choice)
            answers =
                when (outcome) {
                    Outcome.Stale, is Outcome.Refused -> answers - key
                    // Held until the approval leaves the list, so the answer is seen.
                    else -> answers + (key to Quick.Sent(choice))
                }
            when (outcome) {
                Outcome.Stale -> snackbar.showSnackbar(stale)
                is Outcome.Refused -> {
                    haptics.performHapticFeedback(HapticFeedbackType.Reject)
                    snackbar.showSnackbar(refused.format(outcome.describe(resources)))
                }
                else -> haptics.performHapticFeedback(HapticFeedbackType.Confirm)
            }
        }
    }

    val more by remember { derivedStateOf { list.canScrollBackward } }
    val hairline by animateFloatAsState(if (more) 1f else 0f, tween(160), label = "hairline")
    Scaffold(
        topBar = {
            Column {
                TopAppBar(
                    title = {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Image(painterResource(Icons.drawable.collie_mark), null, Modifier.size(28.dp))
                            Spacer(Modifier.width(10.dp))
                            Text(stringResource(R.string.inbox_title), style = MaterialTheme.typography.headlineSmall)
                        }
                    },
                    actions = {
                        IconButton(onClick = {
                            searching = !searching
                            if (!searching) search.clear()
                        }) {
                            Icon(
                                painterResource(if (searching) Icons.drawable.ic_x else Icons.drawable.ic_search),
                                stringResource(R.string.inbox_search),
                            )
                        }
                    },
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                )
                HorizontalDivider(
                    Modifier.graphicsLayer { alpha = hairline },
                    color = MaterialTheme.colorScheme.outlineVariant,
                )
            }
        },
        floatingActionButton = {
            if (hosts.hosts.any { it.linked && it.agents.isNotEmpty() }) {
                ExtendedFloatingActionButton(
                    onClick = { creating = true },
                    icon = { Icon(painterResource(Icons.drawable.ic_plus), null) },
                    text = { Text(stringResource(R.string.inbox_new)) },
                    containerColor = MaterialTheme.colorScheme.primary,
                    contentColor = MaterialTheme.colorScheme.onPrimary,
                )
            }
        },
        snackbarHost = { SnackbarHost(snackbar) },
        containerColor = MaterialTheme.colorScheme.background,
    ) { padding ->
        Column(Modifier.padding(padding).fillMaxSize()) {
            if (searching) SearchField(search) { search.run(scope, collie, hosts.hosts.filter { it.linked }) }
            when {
                searching -> SearchResults(search, list, labels, onOpen)
                hosts.hosts.isEmpty() && hosts.unreached.isEmpty() ->
                    EmptyState(Icons.drawable.ic_server, stringResource(R.string.inbox_no_hosts))
                sessions.isEmpty() &&
                    approvals.isEmpty() &&
                    hosts.hosts.any { it.linked } &&
                    hosts.hosts.none { it.linked && it.agents.isNotEmpty() } ->
                    // Nothing can start here until a host has an agent.
                    EmptyState(Icons.drawable.ic_bot, stringResource(R.string.inbox_no_agents))
                sessions.isEmpty() && approvals.isEmpty() ->
                    EmptyState(Icons.drawable.ic_inbox, stringResource(R.string.inbox_empty))
                else ->
                    LazyColumn(
                        state = list,
                        // Gaps are each item's own: the rows of one card touch.
                        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 96.dp),
                    ) {
                        item(key = "grouping") {
                            SegmentedPill(
                                listOf(stringResource(R.string.inbox_by_host), stringResource(R.string.inbox_recent)),
                                selected = if (recent) 1 else 0,
                                onSelect = { recent = it == 1 },
                                modifier = Modifier.padding(bottom = 8.dp),
                            )
                        }
                        if (approvals.isNotEmpty()) {
                            item(
                                key = "waiting",
                            ) { Waiting(approvals.size, Modifier.animateItem().padding(top = 10.dp)) }
                        }
                        items(approvals, key = { "a:${it.host}:${it.requestId}" }) { approval ->
                            val session = byId[approval.host to approval.session]
                            WaitingCard(
                                approval = approval,
                                title = session?.title?.ifEmpty { null } ?: approval.title,
                                origin =
                                    listOfNotNull(
                                        labels[approval.host] ?: approval.host,
                                        session?.agent,
                                    ).joinToString(" · "),
                                answer = answers[approval.host to approval.requestId],
                                onChoose = { decide(approval, it) },
                                onOpen = { onOpen(approval.host, approval.session) },
                                modifier =
                                    Modifier
                                        .animateItem(
                                            placementSpec = CollieMotion.GentleOffset,
                                        ).padding(top = 8.dp),
                            )
                        }
                        if (recent) {
                            sessionCard(sessions, labels, onOpen)
                        } else {
                            for ((heading, own) in groups) {
                                item(key = "h:${heading.id}") {
                                    HostHeading(
                                        heading,
                                        waiting = waitingBy[heading.id] ?: 0,
                                        modifier =
                                            Modifier
                                                .animateItem(placementSpec = CollieMotion.GentleOffset)
                                                .padding(top = 18.dp, bottom = 8.dp),
                                    )
                                }
                                sessionCard(own, null, onOpen)
                            }
                        }
                    }
            }
        }
    }
    // The sheet needs a host to start on; it goes if the last one does.
    val ready = hosts.hosts.filter { it.linked && it.agents.isNotEmpty() }
    if (creating && ready.isNotEmpty()) {
        NewSessionSheet(
            collie = collie,
            hosts = ready,
            onDismiss = { creating = false },
            onCreated = { host, session ->
                creating = false
                onOpen(host, session)
            },
        )
    }
}

/** A host as the inbox heads its sessions: one it knows, or only an ID its sessions name. */
private data class Heading(
    val id: String,
    val label: String,
    val host: Host?,
)

/** The hosts that have sessions, in the order their latest session moved. */
private fun hostsOf(
    sessions: List<SessionSummary>,
    hosts: List<Host>,
    labels: Map<String, String>,
): List<Heading> =
    sessions.map { it.host }.distinct().map { id -> Heading(id, labels[id] ?: id, hosts.firstOrNull { it.id == id }) }

/** Sessions as rows of one raised card, each row its own list item so they move on their own. */
private fun LazyListScope.sessionCard(
    sessions: List<SessionSummary>,
    labels: Map<String, String>?,
    onOpen: (String, String) -> Unit,
) {
    sessions.forEachIndexed { index, session ->
        // Keyed the same in either grouping, so switching glides the rows rather than replacing them.
        item(key = "s:${session.host}:${session.id}") {
            val first = index == 0
            val last = index == sessions.lastIndex
            val round = 18.dp
            val shape =
                RoundedCornerShape(
                    topStart = if (first) round else 0.dp,
                    topEnd = if (first) round else 0.dp,
                    bottomStart = if (last) round else 0.dp,
                    bottomEnd = if (last) round else 0.dp,
                )
            val edge = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)
            Surface(
                shape = shape,
                color = Tokens.colors.raised,
                modifier =
                    Modifier
                        .animateItem(placementSpec = CollieMotion.GentleOffset)
                        .padding(top = if (first && labels != null) 8.dp else 0.dp)
                        // The card's edge, drawn row by row: the seams between rows stay open.
                        .drawWithContent {
                            drawContent()
                            val stroke = 1.dp.toPx()
                            clipRect(
                                top = if (first) -stroke else stroke,
                                bottom = if (last) size.height + stroke else size.height - stroke,
                            ) {
                                drawOutline(
                                    shape.createOutline(size, layoutDirection, this),
                                    edge,
                                    style = Stroke(stroke),
                                )
                            }
                        },
            ) {
                Column {
                    if (!first) {
                        HorizontalDivider(
                            Modifier.padding(horizontal = 16.dp),
                            color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
                        )
                    }
                    SessionRow(session, labels?.get(session.host)) { onOpen(session.host, session.id) }
                }
            }
        }
    }
}

/** Where the inbox's own answer to an approval stands, until the approval leaves. */
private sealed interface Quick {
    val choice: String

    data class Sending(
        override val choice: String,
    ) : Quick

    data class Sent(
        override val choice: String,
    ) : Quick
}

/** "WAITING ON YOU · 2", the count rolling as approvals come and go. */
@Composable
private fun Waiting(
    count: Int,
    modifier: Modifier = Modifier,
) {
    val amber = MaterialTheme.colorScheme.tertiary
    val style = MaterialTheme.typography.labelMedium.copy(fontWeight = FontWeight.SemiBold, letterSpacing = 1.2.sp)
    Row(modifier.padding(start = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(stringResource(R.string.inbox_waiting).uppercase(), style = style, color = amber)
        Text(" · ", style = style, color = amber)
        RollingNumber(count, style = style, color = amber)
    }
}

/** An approval waiting, answerable here: allow once or deny; anything else opens the session. */
@Composable
private fun WaitingCard(
    approval: Approval,
    title: String,
    origin: String,
    answer: Quick?,
    onChoose: (String) -> Unit,
    onOpen: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val amber = MaterialTheme.colorScheme.tertiary
    val allow =
        approval.choices.firstOrNull { it.kind == ChoiceKind.AllowOnce } ?: approval.choices.firstOrNull { !it.rejects }
    val deny =
        approval.choices.firstOrNull { it.kind == ChoiceKind.RejectOnce } ?: approval.choices.firstOrNull { it.rejects }
    Surface(
        shape = RoundedCornerShape(18.dp),
        color = Tokens.colors.raised,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)),
        modifier = modifier.fillMaxWidth(),
        onClick = onOpen,
    ) {
        Row(Modifier.height(IntrinsicSize.Min)) {
            Box(Modifier.width(4.dp).fillMaxHeight().background(amber))
            Column(Modifier.padding(start = 14.dp, end = 14.dp, top = 12.dp, bottom = 10.dp)) {
                Text(
                    title,
                    style = MaterialTheme.typography.titleMedium,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    origin,
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = JetBrainsMono,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    approval.command?.let { "$ $it" } ?: approval.summary ?: approval.title,
                    style = if (approval.command != null) CodeStyle else MaterialTheme.typography.bodyMedium,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                    modifier =
                        Modifier
                            .padding(vertical = 10.dp)
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(10.dp))
                            .background(Tokens.colors.inset)
                            .padding(horizontal = 12.dp, vertical = 9.dp),
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    allow?.let { QuickChoice(it, filled = true, answer, onChoose) }
                    deny?.let { QuickChoice(it, filled = false, answer, onChoose) }
                    Spacer(Modifier.weight(1f))
                    Text(
                        stringResource(R.string.inbox_open),
                        style = MaterialTheme.typography.labelLarge,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Icon(
                        painterResource(Icons.drawable.ic_chevron_right),
                        null,
                        Modifier.size(16.dp),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}

/** A pill that answers; while its answer goes out it says so, and the other one steps back. */
@Composable
private fun QuickChoice(
    choice: Choice,
    filled: Boolean,
    answer: Quick?,
    onChoose: (String) -> Unit,
) {
    val mine = answer?.choice == choice.id
    val dim =
        animateFloatAsState(
            if (answer != null &&
                !mine
            ) {
                0.32f
            } else {
                1f
            },
            tween(CollieMotion.FADE_FAST_MS),
            label = "dim",
        )
    val fill = MaterialTheme.colorScheme.primary
    val ink = if (filled) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurface
    Row(
        Modifier
            .graphicsLayer { alpha = dim.value }
            .clip(CircleShape)
            .then(
                if (filled) {
                    Modifier.background(fill)
                } else {
                    Modifier.border(1.dp, MaterialTheme.colorScheme.outlineVariant, CircleShape)
                },
            ).clickable(enabled = answer == null) { onChoose(choice.id) }
            .animateContentSize(CollieMotion.StandardSize)
            .padding(horizontal = 14.dp, vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (filled || (mine && answer is Quick.Sent)) {
            Icon(
                painterResource(if (choice.rejects) Icons.drawable.ic_x else Icons.drawable.ic_check),
                null,
                Modifier.size(16.dp),
                tint = ink,
            )
            Spacer(Modifier.width(6.dp))
        }
        // On the filled pill the glint is whatever stands out from its ink.
        val glint = if (filled) (if (ink.luminance() > 0.5f) Color.White else fill) else null
        Shimmer(mine && answer is Quick.Sending, glint = glint) {
            AnimatedContent(
                if (mine) answer else null,
                contentKey = { it?.javaClass },
                transitionSpec = {
                    (
                        fadeIn(
                            tween(100),
                        ) + scaleIn(initialScale = 0.94f)
                    ) togetherWith fadeOut(tween(80))
                },
                label = "quick",
            ) { state ->
                Text(
                    when (state) {
                        is Quick.Sending -> stringResource(R.string.inbox_sending)
                        is Quick.Sent ->
                            stringResource(
                                if (choice.rejects) R.string.inbox_denied else R.string.inbox_allowed,
                            )
                        null -> stringResource(if (filled) R.string.inbox_allow else R.string.inbox_deny)
                    },
                    style = MaterialTheme.typography.labelLarge,
                    color = ink,
                )
            }
        }
    }
}

/** A host above its sessions: how it is reached, and how many of them wait. */
@Composable
private fun HostHeading(
    heading: Heading,
    waiting: Int,
    modifier: Modifier = Modifier,
) {
    val colors = Tokens.colors
    val host = heading.host
    Row(modifier.padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        StatusDot(if (host?.linked == true) colors.live else colors.idle)
        Spacer(Modifier.width(10.dp))
        Text(
            heading.label,
            style = MaterialTheme.typography.titleMedium,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Spacer(Modifier.width(8.dp))
        Text(
            reach(host),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            modifier = Modifier.weight(1f),
        )
        if (waiting > 0) {
            Text(
                pluralStringResource(R.plurals.inbox_host_waiting, waiting, waiting),
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.tertiary,
            )
        }
    }
}

/** "Direct · 12 ms", or offline. */
@Composable
private fun reach(host: Host?): String {
    if (host == null || !host.linked) return stringResource(R.string.inbox_offline)
    val path =
        when (val path = host.path) {
            null -> null
            Path.Direct -> stringResource(R.string.inbox_direct)
            is Path.Relayed -> stringResource(R.string.inbox_relay, path.region)
        }
    return listOfNotNull(path, host.rttMs?.let { "$it ms" }).joinToString(" · ")
}

@Composable
private fun SessionRow(
    session: SessionSummary,
    host: String?,
    onClick: () -> Unit,
) {
    val colors = Tokens.colors
    val ended = session.liveness == Liveness.Dead
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.size(10.dp), contentAlignment = Alignment.Center) {
            when {
                // An ended session is a ring: nothing lives in it.
                ended -> Box(Modifier.size(8.dp).border(1.5.dp, colors.idle, CircleShape))
                session.runningTurn != null -> BreathingDot(colors.live)
                session.liveness == Liveness.Unresponsive -> StatusDot(colors.warning)
                else -> StatusDot(colors.idle)
            }
        }
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Text(
                session.title.ifEmpty { stringResource(R.string.inbox_untitled) },
                style = MaterialTheme.typography.bodyLarge,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            val state =
                when {
                    session.runningTurn != null -> stringResource(R.string.inbox_running)
                    ended -> stringResource(R.string.inbox_ended)
                    else -> stringResource(R.string.inbox_idle)
                }
            val queued = session.queued.takeIf { it > 0 }?.let { stringResource(R.string.inbox_queued, it) }
            Text(
                listOfNotNull(session.agent, host, session.workspace, state, queued).joinToString(" · "),
                style = MaterialTheme.typography.bodySmall,
                fontFamily = JetBrainsMono,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Spacer(Modifier.width(8.dp))
        if (session.approvals > 0) {
            Text(
                "${session.approvals}",
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.tertiary,
                modifier =
                    Modifier
                        .background(MaterialTheme.colorScheme.tertiaryContainer.copy(alpha = 0.6f), CircleShape)
                        .padding(horizontal = 7.dp, vertical = 1.dp),
            )
            Spacer(Modifier.width(8.dp))
        }
        Text(
            ago(session.updatedAtMs),
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.outline,
        )
    }
}

/** A search across every linked host, and what it found. */
private class SearchState {
    var query by mutableStateOf("")
    var hits by mutableStateOf<List<Pair<String, SearchHit>>?>(null)
    var failures by mutableStateOf(emptyList<Pair<String, Outcome.Refused>>())

    fun clear() {
        query = ""
        hits = null
        failures = emptyList()
    }

    fun run(
        scope: CoroutineScope,
        collie: Collie,
        hosts: List<Host>,
    ) {
        val text = query.trim()
        if (text.isEmpty()) return
        scope.launch {
            val found = mutableListOf<Pair<String, SearchHit>>()
            val failed = mutableListOf<Pair<String, Outcome.Refused>>()
            for (host in hosts) {
                when (val outcome = collie.search(host.id, text)) {
                    is Outcome.Hits -> outcome.hits.mapTo(found) { host.id to it }
                    is Outcome.Refused -> failed += host.label to outcome
                    else -> {}
                }
            }
            hits = found
            failures = failed
        }
    }
}

@Composable
private fun SearchField(
    search: SearchState,
    onSearch: () -> Unit,
) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(focus) { focus.requestFocus() }
    OutlinedTextField(
        value = search.query,
        onValueChange = { search.query = it },
        placeholder = { Text(stringResource(R.string.inbox_search_hint)) },
        singleLine = true,
        shape = CircleShape,
        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp).focusRequester(focus),
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
        keyboardActions = KeyboardActions(onSearch = { onSearch() }),
    )
}

/** What the search found, scrolled like the inbox it stands in for. */
@Composable
private fun SearchResults(
    search: SearchState,
    list: LazyListState,
    labels: Map<String, String>,
    onOpen: (String, String) -> Unit,
) {
    LazyColumn(state = list, contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 24.dp)) {
        items(search.failures) { (label, refused) ->
            Text(
                "$label: ${refused.describe(LocalResources.current)}",
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall,
            )
        }
        search.hits?.let { found ->
            if (found.isEmpty()) {
                item { Text(stringResource(R.string.inbox_no_hits), style = MaterialTheme.typography.bodySmall) }
            }
            items(found) { (host, hit) ->
                Column(
                    Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .clickable { onOpen(host, hit.session) }
                        .padding(vertical = 8.dp, horizontal = 4.dp),
                ) {
                    Text(
                        labels[host] ?: host,
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.outline,
                    )
                    Text(
                        hit.snippet,
                        style = MaterialTheme.typography.bodyMedium,
                        maxLines = 3,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}
