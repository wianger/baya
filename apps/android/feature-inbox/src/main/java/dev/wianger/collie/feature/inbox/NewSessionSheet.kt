package dev.wianger.collie.feature.inbox

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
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
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.ChoicePill
import dev.wianger.collie.ui.CodeKeyboard
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.Field
import dev.wianger.collie.ui.SegmentedPill
import kotlinx.coroutines.launch

/** Where a new session comes from. */
private enum class Source { Directory, Worktree, Import }

/**
 * Starts a session: which host, which agent, where, and what first; or
 * imports one the agent keeps itself.
 */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
internal fun NewSessionSheet(
    collie: Collie,
    hosts: List<Host>,
    onDismiss: () -> Unit,
    onCreated: (host: String, session: String) -> Unit,
) {
    var host by remember { mutableStateOf(hosts.first()) }
    var agent by remember { mutableStateOf(host.agents.first()) }
    var source by remember { mutableStateOf(Source.Directory) }
    val worktree = source == Source.Worktree
    val directory = rememberTextFieldState()
    val repo = rememberTextFieldState(host.repos.firstOrNull().orEmpty())
    val base = rememberTextFieldState()
    val prompt = rememberTextFieldState()
    var busy by remember { mutableStateOf(false) }
    val resources = LocalResources.current
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val place = (if (worktree) repo.text else directory.text).trim().toString()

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
                            repo.setTextAndPlaceCursorAtEnd(h.repos.firstOrNull().orEmpty())
                            error = null
                        })
                    }
                }
            }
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
            SegmentedPill(
                listOf(
                    stringResource(R.string.new_directory),
                    stringResource(R.string.new_worktree),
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
                    } else if (shown == Source.Worktree) {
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
                enabled = !busy && place.isNotEmpty(),
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(bottom = 16.dp),
            ) { Text(stringResource(R.string.new_start)) }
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
