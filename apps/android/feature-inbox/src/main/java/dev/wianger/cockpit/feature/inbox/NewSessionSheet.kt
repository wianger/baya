package dev.wianger.cockpit.feature.inbox

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SheetValue
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Host
import dev.wianger.cockpit.core.Outcome
import dev.wianger.cockpit.ui.CodeKeyboard
import dev.wianger.cockpit.ui.CodeStyle
import kotlinx.coroutines.launch

/** Starts a session: which host, which agent, where, and what first. */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
internal fun NewSessionSheet(
    cockpit: Cockpit,
    hosts: List<Host>,
    onDismiss: () -> Unit,
    onCreated: (host: String, session: String) -> Unit,
) {
    var host by remember { mutableStateOf(hosts.first()) }
    var agent by remember { mutableStateOf(host.agents.first()) }
    var worktree by remember { mutableStateOf(false) }
    var directory by remember { mutableStateOf("") }
    var repo by remember { mutableStateOf(host.repos.firstOrNull().orEmpty()) }
    var base by remember { mutableStateOf("") }
    var prompt by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val place = if (worktree) repo.trim() else directory.trim()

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
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (h in hosts) {
                        FilterChip(selected = h == host, onClick = {
                            host = h
                            agent = h.agents.first()
                            repo = h.repos.firstOrNull().orEmpty()
                        }, label = { Text(h.label) })
                    }
                }
            }
            Label(R.string.new_agent)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for (a in host.agents) FilterChip(selected = a == agent, onClick = { agent = a }, label = { Text(a) })
            }
            SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                SegmentedButton(
                    selected = !worktree,
                    onClick = { worktree = false },
                    shape = SegmentedButtonDefaults.itemShape(0, 2),
                ) { Text(stringResource(R.string.new_directory)) }
                SegmentedButton(
                    selected = worktree,
                    onClick = { worktree = true },
                    shape = SegmentedButtonDefaults.itemShape(1, 2),
                ) { Text(stringResource(R.string.new_worktree)) }
            }
            if (worktree) {
                if (host.repos.isNotEmpty()) {
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        for (r in host.repos) {
                            FilterChip(
                                selected = r == repo,
                                onClick = { repo = r },
                                label = { Text(r) },
                            )
                        }
                    }
                }
                OutlinedTextField(
                    value = repo,
                    onValueChange = { repo = it },
                    label = { Text(stringResource(R.string.new_repo)) },
                    singleLine = true,
                    textStyle = CodeStyle,
                    keyboardOptions = CodeKeyboard,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = base,
                    onValueChange = { base = it },
                    label = { Text(stringResource(R.string.new_base)) },
                    singleLine = true,
                    textStyle = CodeStyle,
                    keyboardOptions = CodeKeyboard,
                    modifier = Modifier.fillMaxWidth(),
                )
            } else {
                OutlinedTextField(
                    value = directory,
                    onValueChange = { directory = it },
                    label = { Text(stringResource(R.string.new_path)) },
                    singleLine = true,
                    textStyle = CodeStyle,
                    keyboardOptions = CodeKeyboard,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            OutlinedTextField(
                value = prompt,
                onValueChange = { prompt = it },
                label = { Text(stringResource(R.string.new_prompt)) },
                minLines = 3,
                modifier = Modifier.fillMaxWidth(),
            )
            error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            Button(
                onClick = {
                    busy = true
                    error = null
                    scope.launch {
                        val outcome =
                            cockpit.createSession(
                                host = host.id,
                                agent = agent,
                                directory = place.takeUnless { worktree },
                                repo = place.takeIf { worktree },
                                base = base.trim().ifEmpty { null }.takeIf { worktree },
                                mode = null,
                                prompt = prompt,
                            )
                        busy = false
                        when (outcome) {
                            is Outcome.Created -> onCreated(host.id, outcome.session)
                            is Outcome.Refused -> error = outcome.reason
                            else -> error = outcome.toString()
                        }
                    }
                },
                enabled = !busy && place.isNotEmpty(),
                modifier = Modifier.fillMaxWidth().padding(bottom = 16.dp),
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
