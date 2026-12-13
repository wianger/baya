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
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalResources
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

/**
 * The sessions [agent] keeps itself on [host], by directory and newest
 * first, to import one: [onOpen] is given the session it becomes, or the
 * one it already is.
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
    var kept by remember(host.id, agent) { mutableStateOf<Kept>(Kept.Asking) }
    // The session being imported: one at a time.
    var importing by remember(host.id, agent) { mutableStateOf<String?>(null) }
    var error by remember(host.id, agent) { mutableStateOf<String?>(null) }
    LaunchedEffect(host.id, agent) {
        kept =
            when (val outcome = collie.importable(host.id, agent)) {
                is Outcome.Importable -> Kept.Listed(byDirectory(outcome.sessions), outcome.complete)
                is Outcome.Refused -> Kept.Failed(outcome.describe(resources))
                else -> Kept.Failed(outcome.toString())
            }
    }

    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Note(stringResource(R.string.import_close_first))
        when (val shown = kept) {
            Kept.Asking ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(10.dp))
                    Note(stringResource(R.string.import_asking))
                }
            is Kept.Failed -> Error(shown.why)
            is Kept.Listed -> {
                if (shown.groups.isEmpty()) Note(stringResource(R.string.import_none))
                if (!shown.complete) Note(stringResource(R.string.import_more))
                for (group in shown.groups) {
                    Text(
                        group.cwd,
                        style = CodeStyle,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.StartEllipsis,
                        modifier = Modifier.padding(start = 4.dp, top = 4.dp),
                    )
                    Column {
                        group.sessions.forEachIndexed { i, session ->
                            CardRow(first = i == 0, last = i == group.sessions.lastIndex) {
                                KeptRow(
                                    session,
                                    importing = importing == session.id,
                                    enabled = importing == null,
                                    onClick = {
                                        val already = session.imported
                                        if (already != null) {
                                            onOpen(already)
                                            return@KeptRow
                                        }
                                        importing = session.id
                                        error = null
                                        scope.launch {
                                            when (val outcome = collie.import(host.id, agent, session.id)) {
                                                is Outcome.Created -> onOpen(outcome.session)
                                                is Outcome.Refused -> error = outcome.describe(resources)
                                                else -> error = outcome.toString()
                                            }
                                            importing = null
                                        }
                                    },
                                )
                            }
                        }
                    }
                }
            }
        }
        error?.let { Error(it) }
        Spacer(Modifier.padding(bottom = 16.dp))
    }
}

/** One session an agent keeps: its title, when it was last active, and whether it is here already. */
@Composable
private fun KeptRow(
    session: AgentSession,
    importing: Boolean,
    enabled: Boolean,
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
