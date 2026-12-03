package dev.wianger.cockpit.feature.trust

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
import dev.wianger.cockpit.core.SpikeController

/** The P3 real-device spike: enroll, connect, watch the stream. */
@Composable
fun SpikeScreen(controller: SpikeController) {
    val state by controller.state.collectAsStateWithLifecycle()
    var ticket by remember { mutableStateOf("") }
    Column(
        Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .padding(16.dp)
            .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(state.identity, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
        OutlinedTextField(
            value = ticket,
            onValueChange = { ticket = it.trim() },
            label = { Text(stringResource(R.string.spike_ticket)) },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(onClick = { controller.enroll(ticket) }, enabled = ticket.isNotEmpty()) {
                Text(stringResource(R.string.spike_enroll))
            }
            if (state.connected) {
                Button(onClick = controller::disconnect) { Text(stringResource(R.string.spike_disconnect)) }
            } else {
                Button(onClick = controller::connect, enabled = state.enrolled) {
                    Text(stringResource(R.string.spike_connect))
                }
            }
        }
        state.mismatch?.let { (host, version) ->
            Text(
                stringResource(R.string.spike_upgrade, host, version),
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.titleMedium,
            )
        }
        state.host?.let { Text(stringResource(R.string.spike_host, it)) }
        if (state.path.isNotEmpty()) Text(stringResource(R.string.spike_path, state.path))
        if (state.seq >= 0) Text(stringResource(R.string.spike_ticks, state.seq, state.gaps, state.maxStallMs))
        state.log.asReversed().forEach {
            Text(it, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
        }
    }
}
