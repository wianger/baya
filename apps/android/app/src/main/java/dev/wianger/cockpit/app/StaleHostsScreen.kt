package dev.wianger.cockpit.app

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.wianger.cockpit.R
import dev.wianger.cockpit.core.Boot
import dev.wianger.cockpit.core.Got

/**
 * The hosts were stored by another build: say so, what a reset loses and
 * what it keeps, and reset only when asked.
 */
@Composable
internal fun StaleHostsScreen(
    stale: Boot.StaleHosts,
    reset: () -> Got<Unit>,
) {
    var failed by remember { mutableStateOf<String?>(null) }
    Surface(Modifier.fillMaxSize()) {
        Column(
            Modifier.safeDrawingPadding().padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text(stringResource(R.string.stale_hosts_title), style = MaterialTheme.typography.headlineSmall)
            Text(stringResource(R.string.stale_hosts_body), style = MaterialTheme.typography.bodyLarge)
            Text(
                stringResource(R.string.stale_hosts_versions, stale.found, stale.expected),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Button(onClick = { failed = (reset() as? Got.Failed)?.why }) {
                Text(stringResource(R.string.stale_hosts_reset))
            }
            failed?.let {
                Text(
                    stringResource(R.string.stale_hosts_failed, it),
                    color = MaterialTheme.colorScheme.error,
                )
            }
        }
    }
}
