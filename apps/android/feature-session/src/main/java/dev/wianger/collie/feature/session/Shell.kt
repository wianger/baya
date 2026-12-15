package dev.wianger.collie.feature.session

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.wianger.collie.core.HostTerminals
import dev.wianger.collie.core.Terminal
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.R as Icons

/** Where a session's companion shell is, as its host's terminals say. */
@Immutable
sealed interface ShellState {
    /** None is offered: a snapshot, a closed session, or one not open. */
    data object Hidden : ShellState

    /** The host's terminals are not listed yet. */
    data object Loading : ShellState

    data class Unavailable(
        val why: String,
    ) : ShellState

    /** Asked of the host, not answered yet. */
    data object Starting : ShellState

    /** None: one can be opened. */
    data object None : ShellState

    /** Its shell ended: another can be opened. */
    data object Ended : ShellState

    data class Live(
        val terminal: Int,
    ) : ShellState

    /** Several run: which to show is the user's. */
    data class Several(
        val terminals: List<Int>,
    ) : ShellState
}

/** [session]'s live companion shells among [listed]. */
internal fun liveShells(
    listed: HostTerminals?,
    session: String,
): List<Terminal> = listed?.terminals.orEmpty().filter { it.isShellOf(session) && it.ended == null }

private fun Terminal.isShellOf(session: String) = belongs?.session == session && belongs?.companion == true

/** [session]'s shell as [listed] says, [asking] while the host is asked for one. */
internal fun shellState(
    offered: Boolean,
    listed: HostTerminals?,
    session: String,
    asking: Boolean,
): ShellState {
    val live = liveShells(listed, session)
    return when {
        !offered -> ShellState.Hidden
        asking -> ShellState.Starting
        listed == null -> ShellState.Loading
        listed.unavailable != null -> ShellState.Unavailable(listed.unavailable!!)
        live.size == 1 -> ShellState.Live(live.single().id)
        live.size > 1 -> ShellState.Several(live.map { it.id })
        listed.terminals.any { it.isShellOf(session) } -> ShellState.Ended
        else -> ShellState.None
    }
}

/** The top bar's way to the session's shell, saying where it is. */
@Composable
internal fun ShellAction(
    state: ShellState,
    onShow: (Int) -> Unit,
    onOpen: () -> Unit,
    onChoose: (List<Int>) -> Unit,
    onUnavailable: (String) -> Unit,
) {
    val (label, enabled) =
        when (state) {
            ShellState.Hidden -> return
            ShellState.Loading -> stringResource(R.string.shell_loading) to false
            is ShellState.Unavailable -> stringResource(R.string.shell_unavailable) to true
            ShellState.Starting -> stringResource(R.string.shell_starting) to false
            ShellState.None -> stringResource(R.string.shell_open) to true
            ShellState.Ended -> stringResource(R.string.shell_ended) to true
            is ShellState.Live -> stringResource(R.string.shell_show) to true
            is ShellState.Several -> stringResource(R.string.shell_choose) to true
        }
    IconButton(
        enabled = enabled,
        onClick = {
            when (state) {
                is ShellState.Live -> onShow(state.terminal)
                is ShellState.Several -> onChoose(state.terminals)
                is ShellState.Unavailable -> onUnavailable(state.why)
                ShellState.None, ShellState.Ended -> onOpen()
                ShellState.Hidden, ShellState.Loading, ShellState.Starting -> {}
            }
        },
    ) {
        Box(contentAlignment = Alignment.Center) {
            if (state == ShellState.Starting || state == ShellState.Loading) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
            } else {
                // Dimmed until one runs: the icon says whether it is there.
                val live = state is ShellState.Live || state is ShellState.Several
                Icon(
                    painterResource(Icons.drawable.ic_square_terminal),
                    label,
                    tint =
                        if (live) {
                            MaterialTheme.colorScheme.onSurface
                        } else {
                            MaterialTheme.colorScheme.onSurfaceVariant
                        },
                )
            }
        }
    }
}

/** Which of the session's shells [terminals] to show. */
@Composable
internal fun ChooseShell(
    terminals: List<Terminal>,
    onPick: (Int) -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.shell_choose)) },
        text = {
            Column {
                for (terminal in terminals) {
                    Column(
                        Modifier
                            .fillMaxWidth()
                            .clickable { onPick(terminal.id) }
                            .padding(vertical = 12.dp),
                    ) {
                        Text(
                            terminal.title.ifBlank { stringResource(R.string.shell_untitled) },
                            style = MaterialTheme.typography.bodyLarge,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            "#${terminal.id} · ${terminal.cwd}",
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = JetBrainsMono,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        },
        confirmButton = {},
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.shell_cancel)) } },
    )
}
