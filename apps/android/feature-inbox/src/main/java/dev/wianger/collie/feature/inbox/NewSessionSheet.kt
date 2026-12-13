package dev.wianger.collie.feature.inbox

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.RunAgent
import dev.wianger.collie.core.describe
import dev.wianger.collie.core.mostRunMembers
import dev.wianger.collie.core.newRunId
import dev.wianger.collie.ui.ChoicePill
import dev.wianger.collie.ui.CodeKeyboard
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.Field
import dev.wianger.collie.ui.SegmentedPill
import kotlinx.coroutines.launch
import dev.wianger.collie.ui.Collie as Tokens

/** Where a new session comes from; a run is several, each in a worktree. */
private enum class Source { Directory, Worktree, Run, Import }

/**
 * Starts a session: which host, which agent, where, and what first; or
 * several agents at once on one prompt, each in a worktree of one
 * repository (a run); or imports one the agent keeps itself.
 */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
internal fun NewSessionSheet(
    collie: Collie,
    hosts: List<Host>,
    onDismiss: () -> Unit,
    onCreated: (host: String, session: String) -> Unit,
    onRun: (host: String, run: String) -> Unit,
) {
    var host by remember { mutableStateOf(hosts.first()) }
    var agent by remember { mutableStateOf(host.agents.first()) }
    var source by remember { mutableStateOf(Source.Directory) }
    // A run's agents, each with how many members run it.
    var counts by remember { mutableStateOf(mapOf(host.agents.first() to 1)) }
    val members = counts.values.sum()
    val running = source == Source.Run
    val worktree = source == Source.Worktree || running
    val directory = rememberTextFieldState()
    val repo = rememberTextFieldState(host.repos.firstOrNull().orEmpty())
    val base = rememberTextFieldState()
    val prompt = rememberTextFieldState()
    var busy by remember { mutableStateOf(false) }
    val resources = LocalResources.current
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val place = (if (worktree) repo.text else directory.text).trim().toString()
    // The same run asked again is the same run: a new ID only once what it asks changes.
    val runId = remember(host.id, counts, repo.text, base.text, prompt.text) { newRunId() }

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
            Text(stringResource(R.string.new_title), style = MaterialTheme.typography.titleLarge)
            if (hosts.size > 1) {
                Label(R.string.new_host)
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (h in hosts) {
                        ChoicePill(h.label, h == host, onClick = {
                            host = h
                            agent = h.agents.first()
                            counts = mapOf(h.agents.first() to 1)
                            repo.setTextAndPlaceCursorAtEnd(h.repos.firstOrNull().orEmpty())
                            error = null
                        })
                    }
                }
            }
            if (running) {
                Label(R.string.new_agents)
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (a in host.agents) {
                        val count = counts[a] ?: 0
                        CountPill(
                            a,
                            count,
                            canAdd = members < mostRunMembers(),
                            onChange = {
                                counts = (counts + (a to it)).filterValues { n -> n > 0 }
                                error = null
                            },
                        )
                    }
                }
            } else {
                Label(R.string.new_agent)
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (a in host.agents) {
                        ChoicePill(a, a == agent, onClick = {
                            agent = a
                            error = null
                        })
                    }
                }
            }
            SegmentedPill(
                listOf(
                    stringResource(R.string.new_directory),
                    stringResource(R.string.new_worktree),
                    stringResource(R.string.new_run),
                    stringResource(R.string.new_import),
                ),
                selected = source.ordinal,
                onSelect = {
                    source = Source.entries[it]
                    error = null
                },
            )
            // Where the session works: a directory, a new worktree of a
            // repository, or where the agent's own session did.
            AnimatedContent(
                source,
                transitionSpec = {
                    fadeIn(tween(CollieMotion.FADE_STANDARD_MS)) togetherWith
                        fadeOut(tween(CollieMotion.FADE_FAST_MS))
                },
                label = "place",
            ) { shown ->
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    if (shown == Source.Import) {
                        ImportPane(collie, host, agent, onOpen = { onCreated(host.id, it) })
                    } else if (shown == Source.Worktree || shown == Source.Run) {
                        if (host.repos.isNotEmpty()) {
                            FlowRow(
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                for (r in host.repos) {
                                    ChoicePill(
                                        r,
                                        r == repo.text.toString(),
                                        onClick = { repo.setTextAndPlaceCursorAtEnd(r) },
                                    )
                                }
                            }
                        }
                        Field(
                            repo,
                            stringResource(R.string.new_repo),
                            error = error != null,
                            onEdit = { error = null },
                            textStyle = CodeStyle,
                            keyboardOptions = CodeKeyboard,
                        )
                        Field(
                            base,
                            stringResource(R.string.new_base),
                            onEdit = { error = null },
                            textStyle = CodeStyle,
                            keyboardOptions = CodeKeyboard,
                        )
                    } else {
                        Field(
                            directory,
                            stringResource(R.string.new_path),
                            error = error != null,
                            onEdit = { error = null },
                            textStyle = CodeStyle,
                            keyboardOptions = CodeKeyboard,
                        )
                    }
                }
            }
            if (source == Source.Import) return@Column
            Field(
                prompt,
                stringResource(R.string.new_prompt),
                lines = TextFieldLineLimits.MultiLine(minHeightInLines = 3),
                onEdit = { error = null },
            )
            error?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error) }
            Button(
                onClick = {
                    busy = true
                    error = null
                    scope.launch {
                        val baseText =
                            base.text
                                .trim()
                                .toString()
                                .ifEmpty { null }
                        if (running) {
                            val outcome =
                                collie.createRun(
                                    host = host.id,
                                    run = runId,
                                    agents = host.agents.mapNotNull { a -> counts[a]?.let { RunAgent(a, it) } },
                                    repo = place,
                                    base = baseText,
                                    prompt = prompt.text.toString(),
                                )
                            busy = false
                            when (outcome) {
                                is Outcome.RunKept -> onRun(host.id, outcome.id)
                                is Outcome.Refused -> error = outcome.describe(resources)
                                else -> error = outcome.toString()
                            }
                            return@launch
                        }
                        val outcome =
                            collie.createSession(
                                host = host.id,
                                agent = agent,
                                directory = place.takeUnless { worktree },
                                repo = place.takeIf { worktree },
                                base =
                                    base.text
                                        .trim()
                                        .toString()
                                        .ifEmpty { null }
                                        .takeIf { worktree },
                                mode = null,
                                prompt = prompt.text.toString(),
                            )
                        busy = false
                        when (outcome) {
                            is Outcome.Created -> onCreated(host.id, outcome.session)
                            is Outcome.Refused -> error = outcome.describe(resources)
                            else -> error = outcome.toString()
                        }
                    }
                },
                enabled = !busy && place.isNotEmpty() && (!running || members > 0),
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(bottom = 16.dp),
            ) {
                Text(
                    if (running) {
                        pluralStringResource(R.plurals.new_start_run, members, members)
                    } else {
                        stringResource(R.string.new_start)
                    },
                )
            }
        }
    }
}

/** An agent and how many of a run's members run it: tapping the name adds one, the minus takes one away. */
@Composable
private fun CountPill(
    agent: String,
    count: Int,
    canAdd: Boolean,
    onChange: (Int) -> Unit,
) {
    val chosen = count > 0
    val colors = MaterialTheme.colorScheme
    Row(
        Modifier
            .clip(CircleShape)
            .background(if (chosen) colors.primary else Tokens.colors.inset)
            .heightIn(min = 36.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val ink = if (chosen) colors.onPrimary else colors.onSurface
        Text(
            if (count > 1) "$agent ×$count" else agent,
            style = MaterialTheme.typography.labelLarge,
            color = ink,
            modifier =
                Modifier
                    .clickable(enabled = canAdd) { onChange(count + 1) }
                    .padding(horizontal = 14.dp, vertical = 8.dp),
        )
        if (chosen) {
            Text(
                "−",
                style = MaterialTheme.typography.labelLarge,
                color = ink,
                modifier =
                    Modifier
                        .clickable { onChange(count - 1) }
                        .semantics { contentDescription = agent }
                        .padding(start = 2.dp, end = 14.dp, top = 8.dp, bottom = 8.dp),
            )
        }
    }
}

@Composable
private fun Label(text: Int) {
    Text(
        stringResource(text),
        style = MaterialTheme.typography.labelLarge,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}
