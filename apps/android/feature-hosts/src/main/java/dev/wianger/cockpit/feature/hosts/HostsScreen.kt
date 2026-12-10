package dev.wianger.cockpit.feature.hosts

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Host
import dev.wianger.cockpit.core.Path
import dev.wianger.cockpit.core.Unreached
import dev.wianger.cockpit.ui.CodeKeyboard
import dev.wianger.cockpit.ui.CodeStyle
import dev.wianger.cockpit.ui.JetBrainsMono
import dev.wianger.cockpit.ui.R as Icons

/** The Tailnet's hosts: add one by address, see how each is reached, open a host's desktop. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HostsScreen(
    cockpit: Cockpit,
    onDesktop: (host: String) -> Unit,
) {
    val state by cockpit.hosts.collectAsStateWithLifecycle()
    var address by remember { mutableStateOf("") }
    Scaffold(topBar = { TopAppBar(title = { Text(stringResource(R.string.hosts_title)) }) }) { padding ->
        Column(
            Modifier
                .padding(padding)
                .fillMaxSize()
                .padding(horizontal = 16.dp)
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = address,
                    onValueChange = { address = it.trim() },
                    label = { Text(stringResource(R.string.hosts_address)) },
                    modifier = Modifier.weight(1f),
                    singleLine = true,
                    textStyle = CodeStyle,
                    keyboardOptions = CodeKeyboard,
                )
                Button(
                    onClick = {
                        cockpit.addHost(address)
                        address = ""
                    },
                    enabled = address.isNotEmpty(),
                ) { Text(stringResource(R.string.hosts_add)) }
            }
            for (host in state.hosts) {
                HostCard(host, desktop = { onDesktop(host.id) }, remove = { cockpit.removeHost(host.address) })
            }
            for (unreached in state.unreached) UnreachedCard(unreached) { cockpit.removeHost(unreached.address) }
            Text(
                state.core,
                style = MaterialTheme.typography.labelSmall,
                fontFamily = JetBrainsMono,
                color = MaterialTheme.colorScheme.outline,
            )
        }
    }
}

@Composable
private fun HostCard(
    host: Host,
    desktop: () -> Unit,
    remove: () -> Unit,
) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.fillMaxWidth().padding(12.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    stringResource(if (host.linked) R.string.hosts_linked else R.string.hosts_offline, host.label),
                    style = MaterialTheme.typography.titleMedium,
                    modifier = Modifier.weight(1f),
                )
                if (host.linked && host.desktop) {
                    // The desktop streams over a direct path only.
                    TextButton(onClick = desktop, enabled = host.path == Path.Direct) {
                        Icon(painterResource(Icons.drawable.ic_monitor), null, Modifier.padding(end = 6.dp))
                        Text(stringResource(R.string.hosts_desktop))
                    }
                }
                TextButton(onClick = remove) { Text(stringResource(R.string.hosts_remove)) }
            }
            Text(host.address, fontFamily = JetBrainsMono)
            host.path?.let { path ->
                Text(
                    when (path) {
                        Path.Direct -> stringResource(R.string.hosts_path_direct)
                        is Path.Relayed -> stringResource(R.string.hosts_path_relay, path.region)
                    },
                )
            }
            if (host.linked &&
                host.desktop &&
                host.path != Path.Direct
            ) {
                Text(stringResource(R.string.hosts_desktop_direct_only))
            }
            host.rttMs?.let { Text(stringResource(R.string.hosts_rtt, it)) }
            if (host.agents.isNotEmpty()) Text(stringResource(R.string.hosts_agents, host.agents.joinToString()))
            if (host.repos.isNotEmpty()) Text(stringResource(R.string.hosts_repos, host.repos.joinToString()))
        }
    }
}

@Composable
private fun UnreachedCard(
    unreached: Unreached,
    remove: () -> Unit,
) {
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(
                stringResource(R.string.hosts_connecting, unreached.address),
                style = MaterialTheme.typography.titleMedium,
                modifier = Modifier.weight(1f),
            )
            TextButton(onClick = remove) { Text(stringResource(R.string.hosts_remove)) }
        }
        if (unreached.versionMismatch) {
            Text(stringResource(R.string.hosts_upgrade), color = MaterialTheme.colorScheme.error)
        }
        unreached.problem?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    }
}
