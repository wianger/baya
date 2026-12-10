package dev.wianger.collie.feature.inbox

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Badge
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
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Approval
import dev.wianger.collie.core.ChoiceKind
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.Liveness
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.SearchHit
import dev.wianger.collie.core.SessionSummary
import dev.wianger.collie.ui.ApprovalCard
import dev.wianger.collie.ui.ChoiceButton
import dev.wianger.collie.ui.EmptyState
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.StatusDot
import dev.wianger.collie.ui.ago
import kotlinx.coroutines.launch
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** What an approval's choices draw as. */
fun Approval.buttons() =
    choices.map {
        ChoiceButton(
            it.id,
            it.label,
            it.kind == ChoiceKind.RejectOnce || it.kind == ChoiceKind.RejectAlways,
        )
    }

/** Decides an approval, saying in [snackbar] when the host does not take it. */
suspend fun decide(
    collie: Collie,
    approval: Approval,
    choice: String,
    snackbar: SnackbarHostState,
    stale: String,
    refused: (String) -> String,
) {
    when (val outcome = collie.resolve(approval, choice)) {
        Outcome.Stale -> snackbar.showSnackbar(stale)
        is Outcome.Refused -> snackbar.showSnackbar(refused(outcome.reason))
        else -> {}
    }
}

/** Every host's sessions and what waits on the user, approvals first. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun InboxScreen(
    collie: Collie,
    onOpen: (host: String, session: String) -> Unit,
) {
    val sessions by collie.inbox.collectAsStateWithLifecycle()
    val approvals by collie.approvals.collectAsStateWithLifecycle()
    val hosts by collie.hosts.collectAsStateWithLifecycle()
    val labels = hosts.hosts.associate { it.id to it.label }
    val titles = sessions.associate { (it.host to it.id) to it.title }
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    var deciding by remember { mutableStateOf(emptySet<String>()) }
    var searching by remember { mutableStateOf(false) }
    var creating by remember { mutableStateOf(false) }
    val stale = stringResource(R.string.inbox_stale)
    val refused = stringResource(R.string.inbox_refused)

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.inbox_title)) },
                actions = {
                    IconButton(onClick = { searching = !searching }) {
                        Icon(
                            painterResource(if (searching) Icons.drawable.ic_x else Icons.drawable.ic_search),
                            stringResource(R.string.inbox_search),
                        )
                    }
                },
            )
        },
        floatingActionButton = {
            if (hosts.hosts.any { it.linked && it.agents.isNotEmpty() }) {
                ExtendedFloatingActionButton(
                    onClick = { creating = true },
                    icon = { Icon(painterResource(Icons.drawable.ic_plus), null) },
                    text = { Text(stringResource(R.string.inbox_new)) },
                )
            }
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        Column(Modifier.padding(padding).fillMaxSize()) {
            if (searching) Search(collie, hosts.hosts.filter { it.linked }, labels, onOpen)
            when {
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
                    LazyColumn(contentPadding = PaddingValues(bottom = 88.dp)) {
                        items(approvals, key = { "a:${it.host}:${it.requestId}" }) { approval ->
                            ApprovalCard(
                                title = approval.title,
                                summary = approval.summary,
                                command = approval.command,
                                cwd = approval.cwd,
                                origin = origin(labels, titles, approval),
                                choices = approval.buttons(),
                                busy = approval.requestId in deciding,
                                onChoose = { choice ->
                                    deciding = deciding + approval.requestId
                                    scope.launch {
                                        decide(collie, approval, choice, snackbar, stale) { refused.format(it) }
                                        deciding = deciding - approval.requestId
                                    }
                                },
                                modifier =
                                    Modifier
                                        .padding(horizontal = 16.dp, vertical = 6.dp)
                                        .clickable { onOpen(approval.host, approval.session) },
                            )
                        }
                        items(sessions, key = { "s:${it.host}:${it.id}" }) { session ->
                            SessionRow(
                                session,
                                labels[session.host] ?: session.host,
                            ) { onOpen(session.host, session.id) }
                            HorizontalDivider(Modifier.padding(start = 16.dp))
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

/** Where an approval comes from: its host and session. */
private fun origin(
    labels: Map<String, String>,
    titles: Map<Pair<String, String>, String>,
    approval: Approval,
): String = "${labels[approval.host] ?: approval.host} · ${titles[approval.host to approval.session].orEmpty()}"

@Composable
private fun SessionRow(
    session: SessionSummary,
    host: String,
    onClick: () -> Unit,
) {
    val colors = Tokens.colors
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        StatusDot(
            when {
                session.liveness == Liveness.Dead -> colors.dead
                session.runningTurn != null -> colors.live
                session.liveness == Liveness.Unresponsive -> colors.warning
                else -> colors.idle
            },
        )
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    session.title.ifEmpty { stringResource(R.string.inbox_untitled) },
                    style = MaterialTheme.typography.titleSmall,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                if (session.approvals > 0) {
                    Spacer(Modifier.width(6.dp))
                    Badge(containerColor = MaterialTheme.colorScheme.tertiary) { Text("${session.approvals}") }
                }
            }
            Text(
                "${session.agent} · $host · ${session.workspace}",
                style = MaterialTheme.typography.bodySmall,
                fontFamily = JetBrainsMono,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            val state =
                when {
                    session.runningTurn != null -> stringResource(R.string.inbox_running, session.runningTurn ?: 0)
                    session.liveness == Liveness.Dead -> stringResource(R.string.inbox_ended)
                    else -> stringResource(R.string.inbox_idle)
                }
            val queued = if (session.queued > 0) " · " + stringResource(R.string.inbox_queued, session.queued) else ""
            Text(
                "$state$queued",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Spacer(Modifier.width(8.dp))
        Text(
            ago(session.updatedAtMs),
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.outline,
        )
    }
}

@Composable
private fun Search(
    collie: Collie,
    hosts: List<Host>,
    labels: Map<String, String>,
    onOpen: (String, String) -> Unit,
) {
    var query by remember { mutableStateOf("") }
    var hits by remember { mutableStateOf<List<Pair<String, SearchHit>>?>(null) }
    var failures by remember { mutableStateOf(emptyList<String>()) }
    val scope = rememberCoroutineScope()
    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        OutlinedTextField(
            value = query,
            onValueChange = { query = it },
            placeholder = { Text(stringResource(R.string.inbox_search_hint)) },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
            keyboardActions =
                KeyboardActions(onSearch = {
                    val text = query.trim()
                    if (text.isEmpty()) return@KeyboardActions
                    scope.launch {
                        val found = mutableListOf<Pair<String, SearchHit>>()
                        val failed = mutableListOf<String>()
                        for (host in hosts) {
                            when (val outcome = collie.search(host.id, text)) {
                                is Outcome.Hits -> outcome.hits.mapTo(found) { host.id to it }
                                is Outcome.Refused -> failed += "${host.label}: ${outcome.reason}"
                                else -> {}
                            }
                        }
                        hits = found
                        failures = failed
                    }
                }),
        )
        for (failure in failures) {
            Text(
                failure,
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall,
            )
        }
        hits?.let { found ->
            if (found.isEmpty()) {
                Text(stringResource(R.string.inbox_no_hits), style = MaterialTheme.typography.bodySmall)
            }
            for ((host, hit) in found) {
                Column(
                    Modifier
                        .fillMaxWidth()
                        .clickable { onOpen(host, hit.session) }
                        .padding(vertical = 6.dp),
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
        HorizontalDivider(Modifier.padding(top = 4.dp))
        Spacer(Modifier.size(4.dp))
    }
}
