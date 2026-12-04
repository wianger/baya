package dev.wianger.cockpit.feature.terminal

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.wianger.cockpit.core.LiveTerminal
import dev.wianger.cockpit.core.RenderBackend
import dev.wianger.cockpit.core.RenderInfo
import dev.wianger.cockpit.core.RenderPrefs
import dev.wianger.cockpit.ui.JetBrainsMono
import kotlinx.coroutines.delay
import kotlin.math.roundToInt

private const val REFRESH_MS = 1_000L

/** How the terminal is drawn, and the switches that change it. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun DiagnosticsSheet(
    live: LiveTerminal,
    prefs: RenderPrefs,
    onPrefs: (RenderPrefs) -> Unit,
    onDismiss: () -> Unit,
) {
    var info by remember { mutableStateOf(live.diagnostics()) }
    LaunchedEffect(live) {
        while (true) {
            info = live.diagnostics()
            delay(REFRESH_MS)
        }
    }
    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            Modifier
                .verticalScroll(rememberScrollState())
                .padding(start = 16.dp, end = 16.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(stringResource(R.string.terminal_diagnostics), style = MaterialTheme.typography.titleMedium)
            Facts(info)
            HorizontalDivider()
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    stringResource(R.string.terminal_font_size, prefs.fontSp.roundToInt()),
                    style = MaterialTheme.typography.titleSmall,
                    modifier = Modifier.weight(1f),
                )
                for ((label, step) in listOf("−" to -1f, "+" to 1f)) {
                    val size = prefs.fontSp + step
                    OutlinedButton(
                        enabled = size in RenderPrefs.MIN_FONT_SP..RenderPrefs.MAX_FONT_SP,
                        onClick = { onPrefs(prefs.copy(fontSp = size)) },
                        modifier = Modifier.padding(start = 8.dp),
                    ) { Text(label) }
                }
            }
            Toggle(stringResource(R.string.terminal_disable_vulkan), prefs.disableVulkan) {
                onPrefs(prefs.copy(disableVulkan = it))
            }
            Toggle(stringResource(R.string.terminal_disable_gles), prefs.disableGles) {
                onPrefs(prefs.copy(disableGles = it))
            }
            Text(
                stringResource(R.string.terminal_backend_hint),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun Facts(info: RenderInfo) {
    val backend =
        when (info.backend) {
            RenderBackend.Vulkan -> "Vulkan"
            RenderBackend.Gles -> "OpenGL ES"
            RenderBackend.Canvas -> stringResource(R.string.terminal_backend_canvas)
            null -> stringResource(R.string.terminal_backend_choosing)
        }
    Fact(stringResource(R.string.terminal_backend), backend)
    if (info.adapter.isNotEmpty()) Fact(stringResource(R.string.terminal_adapter), info.adapter)
    for (failure in info.failures) Fact(failure.backend.name, failure.why)
    Fact(stringResource(R.string.terminal_grid), "${info.cols}×${info.rows}")
    Fact(stringResource(R.string.terminal_cell), "${info.cellWidth}×${info.cellHeight} px @ ${info.fontPx} px")
    Fact(stringResource(R.string.terminal_surface), "${info.surfaceWidth}×${info.surfaceHeight}")
    Fact(
        stringResource(R.string.terminal_atlas),
        stringResource(
            R.string.terminal_atlas_value,
            info.glyphs,
            info.maskPages,
            info.colorPages,
            info.evicted,
            info.overflowed,
        ),
    )
    Fact(
        stringResource(R.string.terminal_frames),
        stringResource(R.string.terminal_frames_value, info.frames, info.lastFrameUs),
    )
}

@Composable
private fun Fact(
    label: String,
    value: String,
) = Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
    Text(
        label,
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.weight(0.35f),
    )
    Text(
        value,
        style = MaterialTheme.typography.bodySmall,
        fontFamily = JetBrainsMono,
        modifier = Modifier.weight(0.65f),
    )
}

@Composable
private fun Toggle(
    label: String,
    on: Boolean,
    onChange: (Boolean) -> Unit,
) = Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
    Text(label, modifier = Modifier.weight(1f))
    Switch(checked = on, onCheckedChange = onChange)
}
