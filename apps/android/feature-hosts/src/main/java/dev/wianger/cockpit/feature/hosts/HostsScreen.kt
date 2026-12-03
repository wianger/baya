package dev.wianger.cockpit.feature.hosts

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.cockpit.core.HostsController
import dev.wianger.cockpit.core.Path
import dev.wianger.cockpit.core.Push

/** One host of the Tailnet: link, path, the hosts it knows, pushes. */
@Composable
fun HostsScreen(controller: HostsController) {
    val state by controller.state.collectAsStateWithLifecycle()
    var address by remember { mutableStateOf("") }
    Column(
        Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .padding(16.dp)
            .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(state.core, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
        OutlinedTextField(
            value = address,
            onValueChange = { address = it.trim() },
            label = { Text(stringResource(R.string.hosts_address)) },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (state.hostId != null || state.connecting) {
                Button(onClick = controller::disconnect) { Text(stringResource(R.string.hosts_disconnect)) }
            } else {
                Button(onClick = { controller.connect(address) }, enabled = address.isNotEmpty()) {
                    Text(stringResource(R.string.hosts_connect))
                }
            }
        }
        state.hostId?.let { Text(stringResource(R.string.hosts_host, it)) }
        state.path?.let { path ->
            val text =
                when (path) {
                    Path.Direct -> stringResource(R.string.hosts_path_direct)
                    is Path.Relayed -> stringResource(R.string.hosts_path_relay, path.region)
                }
            Text(text)
        }
        state.rttMs?.let { Text(stringResource(R.string.hosts_rtt, it)) }
        Text(
            when (val push = state.push) {
                Push.None -> stringResource(R.string.hosts_push_none)
                Push.Registered -> stringResource(R.string.hosts_push_registered)
                is Push.Refused -> stringResource(R.string.hosts_push_refused, push.reason)
            },
        )
        if (state.others.isNotEmpty()) {
            Text(stringResource(R.string.hosts_others), style = MaterialTheme.typography.titleSmall)
            for (other in state.others) {
                Text(
                    "${other.label} · ${other.role} · ${other.addrs.joinToString()}",
                    fontFamily = FontFamily.Monospace,
                )
            }
        }
        state.mismatch?.let {
            Text(stringResource(R.string.hosts_upgrade, it), color = MaterialTheme.colorScheme.error)
        }
        state.lastError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    }
}
