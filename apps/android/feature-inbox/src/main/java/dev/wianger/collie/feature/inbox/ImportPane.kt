package dev.wianger.collie.feature.inbox

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.wianger.collie.core.AgentSession
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.KeptIn
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.byDirectory
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.CardRow
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.ago
import kotlinx.coroutines.launch

/** What asking an agent for its sessions came to. */
private sealed interface Kept {
    data object Asking : Kept

    data class Listed(
        val groups: List<KeptIn>,
        val complete: Boolean,
    ) : Kept

    data class Failed(
        val why: String,
    ) : Kept
}

/** The most sessions drawn at once; more on asking. */
private const val PAGE = 100

/**
 * The sessions [agent] keeps itself on [host], by directory and newest first, to import one:
 * [onOpen] is given the session it becomes, or the one it already is. Searched by title,
 * directory or ID; when the agent keeps more than a listing holds, narrowed to one directory,
 * which the import is then checked against too. What failed is said on its row.
 */
@Composable
internal fun ImportPane(
    collie: Collie,
    host: Host,
    agent: String,
    onOpen: (session: String) -> Unit,
) {
    val resources = LocalResources.current
    val scope = rememberCoroutineScope()
    var narrowed by remember(host.id, agent) { mutableStateOf<String?>(null) }
    var kept by remember(host.id, agent) { mutableStateOf<Kept>(Kept.Asking) }
    var query by remember(host.id, agent) { mutableStateOf("") }
    var shown by remember(host.id, agent) { mutableIntStateOf(PAGE) }
    // The session being imported: one at a time; and what failed, by session.
    var importing by remember(host.id, agent) { mutableStateOf<String?>(null) }
    var failed by remember(host.id, agent) { mutableStateOf(emptyMap<String, String>()) }
    LaunchedEffect(host.id, agent, narrowed) {
        kept = Kept.Asking
        kept =
            when (val outcome = collie.importable(host.id, agent, narrowed)) {
                is Outcome.Importable -> Kept.Listed(byDirectory(outcome.sessions), outcome.complete)
                is Outcome.Refused -> Kept.Failed(outcome.describe(resources))
                else -> Kept.Failed(outcome.toString())
            }
    }

    fun import(session: AgentSession) {
        session.imported?.let {
            onOpen(it)
            return
        }
        importing = session.id
        failed = failed - session.id
        scope.launch {
            when (val outcome = collie.import(host.id, agent, session.id, narrowed)) {
                is Outcome.Created -> onOpen(outcome.session)
                is Outcome.Refused -> failed = failed + (session.id to outcome.describe(resources))
                else -> failed = failed + (session.id to outcome.toString())
            }
            importing = null
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Note(stringResource(R.string.import_close_first))
        narrowed?.let { dir ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Note(stringResource(R.string.import_narrowed, dir))
                Spacer(Modifier.weight(1f))
                TextButton(onClick = { narrowed = null }) { Text(stringResource(R.string.import_all)) }
            }
        }
        when (val listed = kept) {
            Kept.Asking ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(10.dp))
                    Note(stringResource(R.string.import_asking))
                }
            is Kept.Failed -> Error(listed.why)
            is Kept.Listed -> {
                if (!listed.complete && narrowed == null) Narrow(onNarrow = { narrowed = it })
                val total = listed.groups.sumOf { it.sessions.size }
                if (total > 8) {
                    OutlinedTextField(
                        query,
                        onValueChange = {
                            query = it
                            shown = PAGE
                        },
                        placeholder = { Text(stringResource(R.string.import_search)) },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
                val groups = remember(listed, query) { filtered(listed.groups, query) }
                if (groups.isEmpty()) Note(stringResource(R.string.import_none))
                var left = shown
                for (group in groups) {
                    if (left <= 0) break
                    val sessions = group.sessions.take(left)
                    left -= sessions.size
                    Text(
                        group.cwd,
                        style = CodeStyle,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.StartEllipsis,
                        modifier =
                            Modifier
                                .padding(start = 4.dp, top = 4.dp)
                                // Past what a listing holds, a directory narrows to itself.
                                .clickable(enabled = !listed.complete && narrowed == null) { narrowed = group.cwd },
                    )
                    Column {
                        sessions.forEachIndexed { i, session ->
                            CardRow(first = i == 0, last = i == sessions.lastIndex) {
                                KeptRow(
                                    session,
                                    importing = importing == session.id,
                                    enabled = importing == null,
                                    failed = failed[session.id],
                                    onClick = { import(session) },
                                )
                            }
                        }
                    }
                }
                val all = groups.sumOf { it.sessions.size }
                if (all > shown) {
                    TextButton(onClick = { shown += PAGE }, Modifier.fillMaxWidth()) {
                        Text(pluralStringResource(R.plurals.import_show_more, all - shown, all - shown))
                    }
                }
            }
        }
        Spacer(Modifier.padding(bottom = 16.dp))
    }
}

/** [groups] with only the sessions whose title, ID or directory holds [query]. */
private fun filtered(
    groups: List<KeptIn>,
    query: String,
): List<KeptIn> {
    val q = query.trim()
    if (q.isEmpty()) return groups
    return groups.mapNotNull { group ->
        val inDir = group.cwd.contains(q, ignoreCase = true)
        val sessions =
            group.sessions.filter {
                inDir || it.id.contains(q, ignoreCase = true) || it.title?.contains(q, ignoreCase = true) == true
            }
        if (sessions.isEmpty()) null else group.copy(sessions = sessions)
    }
}

/** A directory typed to narrow the listing to: what a listing cut short leaves out may be there. */
@Composable
private fun Narrow(onNarrow: (String) -> Unit) {
    var dir by remember { mutableStateOf("") }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Note(stringResource(R.string.import_more))
        Row(verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(
                dir,
                onValueChange = { dir = it },
                placeholder = { Text(stringResource(R.string.import_narrow_hint)) },
                singleLine = true,
                textStyle = CodeStyle,
                modifier = Modifier.weight(1f),
            )
            TextButton(onClick = { onNarrow(dir.trim()) }, enabled = dir.isNotBlank()) {
                Text(stringResource(R.string.import_narrow))
            }
        }
    }
}

/** One session an agent keeps: its title, when it was last active, and whether it is here already. */
@Composable
private fun KeptRow(
    session: AgentSession,
    importing: Boolean,
    enabled: Boolean,
    failed: String?,
    onClick: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            val title = session.title
            Text(
                title ?: session.id,
                style = if (title == null) CodeStyle else MaterialTheme.typography.bodyLarge,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                session.updated?.let(::ago) ?: stringResource(R.string.import_undated),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            // Said where it happened; a tap tries again.
            failed?.let {
                Text(
                    stringResource(R.string.import_failed_row, it),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
        }
        Spacer(Modifier.width(12.dp))
        when {
            importing -> CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
            session.imported != null ->
                Text(
                    stringResource(R.string.import_imported),
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.primary,
                )
        }
    }
}

@Composable
private fun Note(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun Error(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
}
