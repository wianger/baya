package dev.wianger.collie.feature.session

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.wianger.collie.core.Closed
import dev.wianger.collie.core.Integration
import dev.wianger.collie.core.Landing
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.CodeStyle

/** How many paths a list of them names before it says how many more there are. */
private const val NAMED = 5

/** How much of a commit ID is shown. */
private const val SHORT = 7

/**
 * What a stopped worktree session's changes can become: landed or discarded. A session still
 * running is shut down first.
 */
@Composable
internal fun EndBar(
    running: Boolean,
    landsOn: String?,
    ending: Ending,
    enabled: Boolean,
    onShutDown: () -> Unit,
    onLand: () -> Unit,
    onDiscard: () -> Unit,
) {
    Surface(color = MaterialTheme.colorScheme.background) {
        Column(Modifier.navigationBarsPadding()) {
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (running) {
                    Text(
                        stringResource(R.string.end_running),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(onClick = onShutDown) { Text(stringResource(R.string.end_shut_down)) }
                    return@Row
                }
                TextButton(
                    onClick = onDiscard,
                    enabled = enabled,
                    colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error),
                ) {
                    if (ending == Ending.Looking) Busy(MaterialTheme.colorScheme.error)
                    Text(stringResource(R.string.end_discard))
                }
                Spacer(Modifier.weight(1f))
                Button(onClick = onLand, enabled = enabled) {
                    Text(
                        landsOn?.let { stringResource(R.string.end_land_into, it) }
                            ?: stringResource(R.string.end_commit),
                    )
                }
            }
        }
    }
}

@Composable
private fun Busy(color: Color) {
    CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp, color = color)
    Spacer(Modifier.width(8.dp))
}

/** The commit message, and whether the work is brought into the branch it came from. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun LandSheet(
    composing: Ending.Composing,
    message: String,
    onMessage: (String) -> Unit,
    landsOn: String?,
    integrate: Boolean,
    onIntegrate: (Boolean) -> Unit,
    onLand: () -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState =
            rememberBottomSheetState(
                SheetValue.Hidden,
                setOf(SheetValue.Hidden, SheetValue.Expanded),
                confirmValueChange = { it != SheetValue.Hidden || !composing.sending },
            ),
    ) {
        Column(
            Modifier
                .padding(horizontal = 20.dp)
                .verticalScroll(rememberScrollState())
                .navigationBarsPadding()
                .padding(bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text(stringResource(R.string.land_title), style = MaterialTheme.typography.titleLarge)
            OutlinedTextField(
                value = message,
                onValueChange = onMessage,
                label = { Text(stringResource(R.string.land_message)) },
                enabled = !composing.sending,
                minLines = 2,
                maxLines = 5,
                modifier = Modifier.fillMaxWidth(),
            )
            val bringing = integrate && landsOn != null
            if (landsOn != null) {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        stringResource(R.string.land_integrate, landsOn),
                        style = MaterialTheme.typography.bodyLarge,
                        modifier = Modifier.weight(1f),
                    )
                    Switch(checked = integrate, enabled = !composing.sending, onCheckedChange = onIntegrate)
                }
            }
            Text(
                stringResource(
                    when {
                        landsOn == null -> R.string.land_no_branch
                        bringing -> R.string.land_integrate_on
                        else -> R.string.land_integrate_off
                    },
                ),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            composing.failed?.let {
                Text(
                    it.describe(LocalResources.current),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
            Button(
                onClick = onLand,
                enabled = !composing.sending && message.isNotBlank(),
                modifier = Modifier.fillMaxWidth(),
            ) {
                if (composing.sending) Busy(MaterialTheme.colorScheme.onPrimary)
                Text(
                    if (bringing) {
                        stringResource(R.string.end_land_into, landsOn.orEmpty())
                    } else {
                        stringResource(R.string.end_commit)
                    },
                )
            }
        }
    }
}

/** What discarding loses, always confirmed: even a clean worktree is gone for good. */
@Composable
internal fun DiscardDialog(
    confirming: Ending.Confirming,
    onDiscard: () -> Unit,
    onDismiss: () -> Unit,
) {
    val risk = confirming.risk
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.discard_title)) },
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (confirming.changed) {
                    Text(stringResource(R.string.discard_changed_since), color = MaterialTheme.colorScheme.error)
                }
                if (risk.nothing) {
                    Text(stringResource(R.string.discard_nothing))
                } else {
                    Text(stringResource(R.string.discard_loses))
                    Lost(
                        pluralStringResource(R.plurals.discard_files, risk.changed, risk.changed),
                        risk.paths,
                        risk.changed,
                    )
                    if (risk.unlanded > 0) {
                        Text(pluralStringResource(R.plurals.discard_unlanded, risk.unlanded, risk.unlanded))
                    }
                    Lost(
                        pluralStringResource(R.plurals.discard_ignored, risk.ignored, risk.ignored),
                        risk.ignoredPaths,
                        risk.ignored,
                    )
                }
                risk.kept?.let {
                    Text(
                        stringResource(R.string.discard_kept, it.take(SHORT)),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        },
        confirmButton = {
            TextButton(
                onClick = onDiscard,
                enabled = !confirming.sending,
                colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error),
            ) {
                if (confirming.sending) Busy(MaterialTheme.colorScheme.error)
                Text(stringResource(R.string.discard_confirm))
            }
        },
        dismissButton = {
            TextButton(
                onClick = onDismiss,
                enabled = !confirming.sending,
            ) { Text(stringResource(R.string.discard_keep)) }
        },
    )
}

/** "3 changed or new files" and the first of them, when there are any. */
@Composable
private fun Lost(
    heading: String,
    paths: List<String>,
    count: Int,
) {
    if (count == 0) return
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(heading)
        for (path in paths.take(NAMED)) {
            Text(path, style = CodeStyle, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        if (count > NAMED) {
            Text(
                pluralStringResource(R.plurals.discard_more, count - NAMED, count - NAMED),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

/**
 * A land that committed without bringing the work in: what became of it and what to do next.
 * Its IDs and paths can be copied.
 */
@Composable
internal fun LandedCard(
    landing: Landing,
    modifier: Modifier = Modifier,
) {
    val into = landing.into.orEmpty()
    val what =
        when (val integration = landing.integration) {
            is Integration.CheckedOut -> stringResource(R.string.landed_checked_out, into, integration.worktree)
            is Integration.Conflicts ->
                pluralStringResource(R.plurals.landed_conflicts, integration.paths.size, into, integration.paths.size)
            Integration.Moved -> stringResource(R.string.landed_moved, into)
            Integration.NoBranch -> stringResource(R.string.landed_no_branch)
            Integration.Altered -> stringResource(R.string.landed_altered)
            Integration.NotAsked, Integration.Already, Integration.FastForward, is Integration.Merged -> null
        }
    Surface(
        color = MaterialTheme.colorScheme.secondaryContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = modifier.fillMaxWidth(),
    ) {
        SelectionContainer {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(
                    landing.branch?.let { stringResource(R.string.landed_committed_on, it, landing.commit.take(SHORT)) }
                        ?: stringResource(R.string.landed_committed, landing.commit.take(SHORT)),
                    style = MaterialTheme.typography.titleSmall,
                )
                what?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
                (landing.integration as? Integration.Conflicts)?.paths?.take(NAMED)?.forEach {
                    Text(it, style = CodeStyle)
                }
            }
        }
    }
}

/** How the session ended, over what it changed: landed work stays readable, discarded does not. */
@Composable
internal fun ClosedNote(
    closed: Closed,
    modifier: Modifier = Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.secondaryContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = modifier.fillMaxWidth(),
    ) {
        SelectionContainer {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                when (closed) {
                    is Closed.Landed ->
                        Text(
                            stringResource(R.string.closed_landed, closed.into, closed.commit.take(SHORT)),
                            style = MaterialTheme.typography.titleSmall,
                        )
                    is Closed.Discarded -> {
                        Text(stringResource(R.string.closed_discarded), style = MaterialTheme.typography.titleSmall)
                        closed.kept?.let {
                            Text(
                                stringResource(R.string.closed_kept, it.take(SHORT)),
                                style = MaterialTheme.typography.bodySmall,
                            )
                        }
                    }
                }
            }
        }
    }
}
