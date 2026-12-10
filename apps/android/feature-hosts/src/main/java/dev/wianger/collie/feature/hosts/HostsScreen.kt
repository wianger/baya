package dev.wianger.collie.feature.hosts

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.Path
import dev.wianger.collie.core.Unreached
import dev.wianger.collie.ui.CodeKeyboard
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.StatusDot
import dev.wianger.collie.ui.Collie as Palette
import dev.wianger.collie.ui.R as Icons

/**
 * The Tailnet's hosts: how each is reached, what it runs, its desktop. A
 * host is added by the address of any one of them; the rest are found
 * through it.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HostsScreen(
    collie: Collie,
    onDesktop: (host: String) -> Unit,
) {
    val state by collie.hosts.collectAsStateWithLifecycle()
    var adding by rememberSaveable { mutableStateOf(false) }
    val empty = state.hosts.isEmpty() && state.unreached.isEmpty()
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.hosts_title)) },
                actions = {
                    if (!empty) {
                        IconButton(onClick = { adding = true }) {
                            Icon(painterResource(Icons.drawable.ic_plus), stringResource(R.string.hosts_add_title))
                        }
                    }
                },
            )
        },
    ) { padding ->
        if (empty) {
            FirstHost(Modifier.padding(padding), add = collie::addHost)
            return@Scaffold
        }
        LazyColumn(
            Modifier.padding(padding).fillMaxSize(),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            items(state.hosts, key = { "host/" + it.id }) { host ->
                HostCard(host, desktop = { onDesktop(host.id) }, remove = { collie.removeHost(host.address) })
            }
            items(state.unreached, key = { "address/" + it.address }) { unreached ->
                UnreachedCard(unreached) { collie.removeHost(unreached.address) }
            }
            item(key = "version") {
                Text(
                    stringResource(R.string.hosts_version, state.core.removePrefix("core ")),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.outline,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
                )
            }
        }
    }
    if (adding) {
        ModalBottomSheet(onDismissRequest = { adding = false }) {
            AddHost(
                Modifier.padding(horizontal = 24.dp).padding(bottom = 24.dp),
                add = {
                    collie.addHost(it)
                    adding = false
                },
            )
        }
    }
}

/** No host yet: what a host is, and where its address comes from. */
@Composable
private fun FirstHost(
    modifier: Modifier,
    add: (String) -> Unit,
) {
    Column(
        modifier.fillMaxSize().padding(horizontal = 24.dp).imePadding(),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(
            painterResource(Icons.drawable.ic_server),
            null,
            Modifier.size(40.dp),
            tint = MaterialTheme.colorScheme.outline,
        )
        Spacer(Modifier.height(16.dp))
        Text(stringResource(R.string.hosts_empty), style = MaterialTheme.typography.titleMedium)
        Spacer(Modifier.height(24.dp))
        AddHost(Modifier.fillMaxWidth(), add)
    }
}

/** The address of one host of the Tailnet, and why one is enough. */
@Composable
private fun AddHost(
    modifier: Modifier,
    add: (String) -> Unit,
) {
    var address by rememberSaveable { mutableStateOf("") }
    val submit = { if (address.isNotEmpty()) add(address) }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(stringResource(R.string.hosts_add_title), style = MaterialTheme.typography.titleMedium)
        Text(
            stringResource(R.string.hosts_add_hint),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        OutlinedTextField(
            value = address,
            onValueChange = { address = it.trim() },
            label = { Text(stringResource(R.string.hosts_address)) },
            placeholder = { Text("100.64.0.1", style = CodeStyle) },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            textStyle = CodeStyle,
            keyboardOptions = CodeKeyboard.copy(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { submit() }),
        )
        Button(onClick = submit, enabled = address.isNotEmpty(), modifier = Modifier.align(Alignment.End)) {
            Text(stringResource(R.string.hosts_add))
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun HostCard(
    host: Host,
    desktop: () -> Unit,
    remove: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(start = 16.dp, end = 4.dp, top = 8.dp, bottom = 14.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                StatusDot(if (host.linked) Palette.colors.live else Palette.colors.idle)
                Spacer(Modifier.size(10.dp))
                Column(Modifier.weight(1f).padding(vertical = 6.dp)) {
                    Text(host.label, style = MaterialTheme.typography.titleMedium)
                    Text(
                        reach(host),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (host.linked && host.desktop) {
                    // The desktop streams over a direct path only.
                    FilledTonalButton(
                        onClick = desktop,
                        enabled = host.path == Path.Direct,
                        contentPadding = PaddingValues(horizontal = 14.dp),
                    ) {
                        Icon(painterResource(Icons.drawable.ic_monitor), null, Modifier.size(18.dp))
                        Spacer(Modifier.size(6.dp))
                        Text(stringResource(R.string.hosts_desktop))
                    }
                }
                More(remove)
            }
            Column(Modifier.padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    host.address,
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = JetBrainsMono,
                    color = MaterialTheme.colorScheme.outline,
                    modifier = Modifier.padding(start = 18.dp),
                )
                if (host.linked && host.desktop && host.path != null && host.path != Path.Direct) {
                    Note(stringResource(R.string.hosts_desktop_direct_only))
                }
                if (host.linked && host.agents.isEmpty()) {
                    Note(stringResource(R.string.hosts_no_agents))
                }
                if (host.agents.isNotEmpty() || host.repos.isNotEmpty()) {
                    FlowRow(
                        Modifier.padding(start = 18.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        for (agent in host.agents) Tag(agent, Icons.drawable.ic_bot)
                        for (repo in host.repos) Tag(repo, Icons.drawable.ic_git_branch)
                    }
                }
            }
        }
    }
}

/** How the host is reached, in a few words. */
@Composable
private fun reach(host: Host): String {
    if (!host.linked) return stringResource(R.string.hosts_offline)
    val path =
        when (val path = host.path) {
            null -> stringResource(R.string.hosts_linked)
            Path.Direct -> stringResource(R.string.hosts_path_direct)
            is Path.Relayed -> stringResource(R.string.hosts_path_relay, path.region)
        }
    return host.rttMs?.let { stringResource(R.string.hosts_reach_rtt, path, it) } ?: path
}

@Composable
private fun Note(text: String) {
    Row(Modifier.padding(start = 18.dp), verticalAlignment = Alignment.Top) {
        Icon(
            painterResource(Icons.drawable.ic_triangle_alert),
            null,
            Modifier.size(16.dp).padding(top = 2.dp),
            tint = Palette.colors.warning,
        )
        Spacer(Modifier.size(8.dp))
        Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun Tag(
    text: String,
    icon: Int,
) {
    Row(
        Modifier
            .background(MaterialTheme.colorScheme.surfaceContainerHigh, RoundedCornerShape(8.dp))
            .padding(horizontal = 8.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(painterResource(icon), null, Modifier.size(14.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.size(4.dp))
        Text(text, style = MaterialTheme.typography.labelMedium, fontFamily = JetBrainsMono)
    }
}

@Composable
private fun More(remove: () -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box {
        IconButton(onClick = { open = true }) {
            Icon(painterResource(Icons.drawable.ic_ellipsis_vertical), stringResource(R.string.hosts_more))
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            DropdownMenuItem(
                text = { Text(stringResource(R.string.hosts_remove)) },
                leadingIcon = { Icon(painterResource(Icons.drawable.ic_trash), null) },
                onClick = {
                    open = false
                    remove()
                },
            )
        }
    }
}

@Composable
private fun UnreachedCard(
    unreached: Unreached,
    remove: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(start = 16.dp, end = 4.dp, top = 8.dp, bottom = 14.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                val failed = unreached.versionMismatch || unreached.problem != null
                if (failed) {
                    StatusDot(Palette.colors.dead)
                } else {
                    CircularProgressIndicator(Modifier.size(10.dp), strokeWidth = 1.5.dp)
                }
                Spacer(Modifier.size(10.dp))
                Column(Modifier.weight(1f).padding(vertical = 6.dp)) {
                    Text(unreached.address, style = MaterialTheme.typography.titleMedium, fontFamily = JetBrainsMono)
                    Text(
                        stringResource(R.string.hosts_connecting),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                More(remove)
            }
            if (unreached.versionMismatch) {
                Text(
                    stringResource(R.string.hosts_upgrade),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.padding(start = 18.dp, end = 12.dp),
                )
            }
            unreached.problem?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.padding(start = 18.dp, end = 12.dp),
                )
            }
        }
    }
}
