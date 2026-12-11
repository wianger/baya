package dev.wianger.collie.feature.session

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.wianger.collie.core.ConfigCategory
import dev.wianger.collie.core.ConfigKind
import dev.wianger.collie.core.ConfigOption

/** The name of the mode the agent is in, if it has modes. */
internal fun modeName(config: List<ConfigOption>): String? {
    val mode = config.firstOrNull { it.category == ConfigCategory.Mode } ?: return null
    val select = mode.kind as? ConfigKind.Select ?: return null
    return select.choices.firstOrNull { it.value == select.current }?.name ?: select.current
}

/** The name of the model the agent uses, if it says. */
internal fun modelName(config: List<ConfigOption>): String? {
    val model = config.firstOrNull { it.category == ConfigCategory.Model } ?: return null
    val select = model.kind as? ConfigKind.Select ?: return null
    return select.choices.firstOrNull { it.value == select.current }?.name ?: select.current
}

/** The agent's settings, each changed in place; a change in flight holds its option. */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
internal fun SettingsSheet(
    config: List<ConfigOption>,
    busy: Set<String>,
    onChoice: (option: String, value: String) -> Unit,
    onSwitch: (option: String, on: Boolean) -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberBottomSheetState(SheetValue.Hidden, setOf(SheetValue.Hidden, SheetValue.Expanded)),
    ) {
        Column(
            Modifier
                .padding(horizontal = 20.dp)
                .verticalScroll(rememberScrollState())
                .navigationBarsPadding()
                .padding(bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text(stringResource(R.string.session_settings), style = MaterialTheme.typography.titleLarge)
            for (option in config) {
                val held = "config:${option.id}" in busy
                when (val kind = option.kind) {
                    is ConfigKind.Select ->
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Heading(option)
                            for ((group, choices) in kind.choices.groupBy { it.group }) {
                                group?.let {
                                    Text(
                                        it,
                                        style = MaterialTheme.typography.labelMedium,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                    for (choice in choices) {
                                        FilterChip(
                                            selected = choice.value == kind.current,
                                            enabled = !held,
                                            onClick = {
                                                if (choice.value !=
                                                    kind.current
                                                ) {
                                                    onChoice(option.id, choice.value)
                                                }
                                            },
                                            label = { Text(choice.name) },
                                        )
                                    }
                                }
                            }
                            kind.choices.firstOrNull { it.value == kind.current }?.description?.let {
                                Text(
                                    it,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    is ConfigKind.Switch ->
                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                            Column(Modifier.weight(1f)) { Heading(option) }
                            Switch(checked = kind.on, enabled = !held, onCheckedChange = { onSwitch(option.id, it) })
                        }
                }
            }
        }
    }
}

@Composable
private fun Heading(option: ConfigOption) {
    Text(option.name, style = MaterialTheme.typography.labelLarge)
    option.description?.let {
        Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
