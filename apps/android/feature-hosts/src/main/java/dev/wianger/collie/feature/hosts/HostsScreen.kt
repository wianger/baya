package dev.wianger.collie.feature.hosts

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Host
import dev.wianger.collie.core.Path
import dev.wianger.collie.core.Unreached
import dev.wianger.collie.ui.BreathingDot
import dev.wianger.collie.ui.CodeKeyboard
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.RollingNumber
import dev.wianger.collie.ui.StatusDot
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlin.math.abs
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
    onLicences: () -> Unit,
) {
    val state by collie.hosts.collectAsStateWithLifecycle()
    // Per host, its sessions and how many run: only that, so a session's news redraws no card.
    val counts by remember(collie) {
        collie.inbox
            .map { sessions ->
                sessions.groupBy { it.host }.mapValues { (_, own) -> own.size to own.count { it.runningTurn != null } }
            }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(emptyMap())
    var adding by rememberSaveable { mutableStateOf(false) }
    val empty = state.hosts.isEmpty() && state.unreached.isEmpty()
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    val notSaved = stringResource(R.string.hosts_not_saved)
    // Cards whose edit is being saved: not edited again meanwhile.
    var saving by remember { mutableStateOf(emptySet<String>()) }
    val edit = { key: String, save: suspend () -> Got<Unit> ->
        if (key !in saving) {
            saving = saving + key
            scope.launch {
                val got = save()
                saving = saving - key
                if (got is Got.Failed) snackbar.showSnackbar(notSaved.format(got.why))
            }
        }
    }
    Scaffold(
        snackbarHost = { SnackbarHost(snackbar) },
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.hosts_title), style = MaterialTheme.typography.headlineSmall) },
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
            val linked = state.hosts.count { it.linked }
            item(key = "summary") { Summary(linked, state.hosts.size + state.unreached.size) }
            items(state.hosts, key = { "host/" + it.id }) { host ->
                val (sessions, running) = counts[host.id] ?: (0 to 0)
                HostCard(
                    host,
                    sessions = sessions,
                    running = running,
                    desktop = { onDesktop(host.id) },
                    // While another host is linked, it would name this one
                    // again at once: only the last linked can be forgotten.
                    forget =
                        if (!host.linked || linked == 1) {
                            { edit("host/" + host.id) { collie.forgetHost(host.id) } }
                        } else {
                            null
                        },
                    saving = "host/" + host.id in saving,
                    modifier = Modifier.animateItem(),
                )
            }
            items(state.unreached, key = { "address/" + it.address }) { unreached ->
                val key = "address/" + unreached.address
                UnreachedCard(unreached, saving = key in saving, Modifier.animateItem()) {
                    edit(key) { collie.forgetAddress(unreached.address) }
                }
            }
            item(key = "version") {
                // Quiet, but plainly something to tap.
                Text(
                    stringResource(R.string.hosts_version, state.core.removePrefix("core ")),
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.outline,
                    textAlign = TextAlign.Center,
                    modifier =
                        Modifier
                            .fillMaxWidth()
                            .padding(top = 12.dp)
                            .clickable(role = Role.Button, onClick = onLicences)
                            .padding(vertical = 12.dp),
                )
            }
        }
    }
    if (adding) {
        ModalBottomSheet(onDismissRequest = { adding = false }) {
            AddHost(
                Modifier.padding(horizontal = 24.dp).padding(bottom = 24.dp),
                add = collie::addHost,
                added = { adding = false },
            )
        }
    }
}

/** No host yet: what a host is, and where its address comes from. */
@Composable
private fun FirstHost(
    modifier: Modifier,
    add: suspend (String) -> Got<Unit>,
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
        AddHost(Modifier.fillMaxWidth(), add, added = {})
    }
}

/**
 * The address of one host of the Tailnet, and why one is enough. It is
 * saved before [added]; one not saved stays, with why.
 */
@Composable
private fun AddHost(
    modifier: Modifier,
    add: suspend (String) -> Got<Unit>,
    added: () -> Unit,
) {
    var address by rememberSaveable { mutableStateOf("") }
    var saving by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val submit = {
        if (address.isNotEmpty() && !saving) {
            saving = true
            failed = null
            scope.launch {
                when (val got = add(address)) {
                    is Got.Ok -> added()
                    is Got.Failed -> failed = got.why
                }
                saving = false
            }
        }
    }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(stringResource(R.string.hosts_add_title), style = MaterialTheme.typography.titleMedium)
        Text(
            stringResource(R.string.hosts_add_hint),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        OutlinedTextField(
            value = address,
            onValueChange = {
                address = it.trim()
                failed = null
            },
            label = { Text(stringResource(R.string.hosts_address)) },
            isError = failed != null,
            supportingText = failed?.let { { Text(stringResource(R.string.hosts_not_saved, it)) } },
            enabled = !saving,
            placeholder = { Text("100.64.0.1", style = CodeStyle) },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            textStyle = CodeStyle,
            keyboardOptions = CodeKeyboard.copy(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { submit() }),
        )
        Button(onClick = submit, enabled = address.isNotEmpty() && !saving, modifier = Modifier.align(Alignment.End)) {
            Box(contentAlignment = Alignment.Center) {
                // The label keeps the button's width while it saves.
                Text(stringResource(R.string.hosts_add), Modifier.alpha(if (saving) 0f else 1f))
                if (saving) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
            }
        }
    }
}

/** How many hosts answer, at a glance. */
@Composable
private fun Summary(
    linked: Int,
    known: Int,
) {
    Surface(
        shape = RoundedCornerShape(20.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(Modifier.padding(horizontal = 16.dp, vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
            StatusDot(if (linked > 0) Palette.colors.live else Palette.colors.idle)
            Spacer(Modifier.size(10.dp))
            Text(
                pluralStringResource(R.plurals.hosts_linked_of, known, linked, known),
                style = MaterialTheme.typography.titleSmall,
            )
        }
    }
}

/** A card that floats above the page. */
@Composable
private fun Raised(
    modifier: Modifier,
    content: @Composable () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(20.dp),
        color = Palette.colors.raised,
        shadowElevation = 1.dp,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)),
        modifier = modifier.fillMaxWidth(),
        content = content,
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun HostCard(
    host: Host,
    sessions: Int,
    running: Int,
    desktop: () -> Unit,
    forget: (() -> Unit)?,
    saving: Boolean,
    modifier: Modifier = Modifier,
) {
    val faded = animateFloatAsState(if (host.linked) 1f else 0.6f, tween(220), label = "faded")
    Raised(modifier) {
        Column(
            Modifier.padding(start = 16.dp, end = 4.dp, top = 10.dp, bottom = 14.dp).graphicsLayer {
                alpha =
                    faded.value
            },
        ) {
            // As tall as the menu's button, and clear of the edge, whether
            // the menu is there or not.
            Row(Modifier.heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                val dot by animateColorAsState(
                    if (host.linked) Palette.colors.live else Palette.colors.idle,
                    tween(220),
                    label = "dot",
                )
                StatusDot(dot)
                Spacer(Modifier.size(10.dp))
                Text(
                    host.label,
                    style = MaterialTheme.typography.titleMedium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (host.linked && host.desktop) {
                    // The desktop streams over a direct path only.
                    // Disabled, it dims the way Material dims it, and no further.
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
                if (forget != null) More(forget, saving) else Spacer(Modifier.size(12.dp))
            }
            Row(
                Modifier.padding(start = 18.dp, end = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Reach(host)
                Text(
                    host.address,
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = JetBrainsMono,
                    color = MaterialTheme.colorScheme.outline,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Column(
                Modifier.padding(end = 12.dp).animateContentSize(CollieMotion.StandardSize),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (!host.linked && (host.versionMismatch || host.problem != null)) {
                    Text(
                        if (host.versionMismatch) stringResource(R.string.hosts_upgrade) else host.problem.orEmpty(),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.padding(start = 18.dp, top = 6.dp),
                    )
                }
                if (host.linked && host.desktop && host.path != null && host.path != Path.Direct) {
                    Spacer(Modifier.size(0.dp))
                    Note(stringResource(R.string.hosts_desktop_direct_only))
                }
                if (host.linked && host.agents.isEmpty()) {
                    Spacer(Modifier.size(0.dp))
                    Note(stringResource(R.string.hosts_no_agents))
                }
                if (host.agents.isNotEmpty() || host.repos.isNotEmpty() || sessions > 0) {
                    HorizontalDivider(
                        Modifier.padding(start = 18.dp, top = 6.dp),
                        color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
                    )
                    Row(Modifier.padding(start = 18.dp), verticalAlignment = Alignment.CenterVertically) {
                        FlowRow(
                            Modifier.weight(1f),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            for (agent in host.agents) Tag(agent)
                        }
                        Counts(host.repos.size, sessions, running)
                    }
                }
            }
        }
    }
}

/** How the host is reached: a pill tinted by the path, its round trip rolling as it changes. */
@Composable
private fun Reach(host: Host) {
    val colors = Palette.colors
    val path = host.path
    val (text, tint) =
        when {
            !host.linked -> stringResource(R.string.hosts_offline) to colors.idle
            path == null -> stringResource(R.string.hosts_linked) to colors.live
            path is Path.Relayed -> stringResource(R.string.hosts_path_relay, path.region) to colors.warning
            else -> stringResource(R.string.hosts_path_direct) to colors.live
        }
    val wash by animateColorAsState(tint, tween(220), label = "wash")
    // Jitter of a millisecond or two is not news.
    var shown by remember { mutableStateOf(host.rttMs) }
    LaunchedEffect(host.rttMs) {
        val now = host.rttMs
        val was = shown
        if (now != null && (was == null || abs(now - was) >= 2)) shown = now
    }
    val rtt = shown ?: host.rttMs ?: 0
    Row(
        Modifier
            .clip(RoundedCornerShape(8.dp))
            .background(wash.copy(alpha = 0.12f))
            .padding(horizontal = 8.dp, vertical = 3.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val style = MaterialTheme.typography.labelMedium
        Text(text, style = style, color = wash)
        if (host.linked && host.rttMs != null) {
            Text(" · ", style = style, color = wash)
            RollingNumber(rtt, style = style, color = wash)
            Text(" ms", style = style, color = wash)
        }
    }
}

/** "2 repos · 1 running": what the host holds, quietly. */
@Composable
private fun Counts(
    repos: Int,
    sessions: Int,
    running: Int,
) {
    val parts =
        listOfNotNull(
            repos.takeIf { it > 0 }?.let { pluralStringResource(R.plurals.hosts_repos, it, it) },
            when {
                running > 0 -> pluralStringResource(R.plurals.hosts_running, running, running)
                sessions > 0 -> pluralStringResource(R.plurals.hosts_sessions, sessions, sessions)
                else -> null
            },
        )
    if (parts.isNotEmpty()) {
        Text(
            parts.joinToString(" · "),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(start = 8.dp),
        )
    }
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
private fun Tag(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.labelMedium,
        fontFamily = JetBrainsMono,
        modifier =
            Modifier
                .background(MaterialTheme.colorScheme.surfaceContainerHigh, CircleShape)
                .padding(horizontal = 10.dp, vertical = 4.dp),
    )
}

@Composable
private fun More(
    forget: () -> Unit,
    saving: Boolean,
) {
    var open by remember { mutableStateOf(false) }
    Box {
        IconButton(onClick = { open = true }, enabled = !saving) {
            Icon(painterResource(Icons.drawable.ic_ellipsis_vertical), stringResource(R.string.hosts_more))
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            DropdownMenuItem(
                text = { Text(stringResource(R.string.hosts_forget)) },
                leadingIcon = { Icon(painterResource(Icons.drawable.ic_trash), null) },
                onClick = {
                    open = false
                    forget()
                },
            )
        }
    }
}

@Composable
private fun UnreachedCard(
    unreached: Unreached,
    saving: Boolean,
    modifier: Modifier,
    forget: () -> Unit,
) {
    Raised(modifier) {
        Column(Modifier.padding(start = 16.dp, end = 4.dp, top = 8.dp, bottom = 14.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                val failed = unreached.versionMismatch || unreached.problem != null
                if (failed) {
                    StatusDot(Palette.colors.dead)
                } else {
                    BreathingDot(MaterialTheme.colorScheme.tertiary)
                }
                Spacer(Modifier.size(10.dp))
                Column(Modifier.weight(1f).padding(vertical = 6.dp)) {
                    Text(unreached.address, style = MaterialTheme.typography.titleMedium, fontFamily = JetBrainsMono)
                    Text(
                        stringResource(if (failed) R.string.hosts_not_reached else R.string.hosts_connecting),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                More(forget, saving)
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
