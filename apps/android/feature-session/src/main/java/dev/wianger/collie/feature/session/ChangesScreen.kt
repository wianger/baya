package dev.wianger.collie.feature.session

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.wianger.collie.core.Closed
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.FileChange
import dev.wianger.collie.core.FileEntry
import dev.wianger.collie.core.FileKind
import dev.wianger.collie.core.FileSource
import dev.wianger.collie.core.Landing
import dev.wianger.collie.core.Liveness
import dev.wianger.collie.core.WorkspaceMode
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.CardRow
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.EmptyState
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** How many lines of a file's patch show at first, and each time more are asked for. */
private const val PATCH_LINES = 400

/** The next page is asked for once the list comes this near its last file. */
private const val NEAR_END = 12

/**
 * What a session changed in its workspace since its base: the files with their counts, each
 * opening onto its patch. A listing is of one state of the files; refreshing takes a new one.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChangesScreen(
    collie: Collie,
    host: String,
    session: String,
    onBack: () -> Unit,
    onView: (FileSource) -> Unit,
) {
    val model = viewModel(key = "changes/$host/$session") { ChangesViewModel(collie, host, session) }
    val listing by model.listing.collectAsStateWithLifecycle()
    val open by model.open.collectAsStateWithLifecycle()
    val row by model.row.collectAsStateWithLifecycle()
    val closed by model.closed.collectAsStateWithLifecycle()
    val ending by model.ending.collectAsStateWithLifecycle()
    val landed by model.landed.collectAsStateWithLifecycle()
    // A session working in the directory itself: what changed there is not its own only.
    val direct = row?.workspaceMode == WorkspaceMode.Direct
    val snackbar = remember { SnackbarHostState() }
    val resources = LocalResources.current
    val changedNote = stringResource(R.string.end_changed)
    LaunchedEffect(model) {
        model.notes.collect { note ->
            snackbar.showSnackbar(
                when (note) {
                    EndNote.Changed -> changedNote
                    is EndNote.Refused -> note.why.describe(resources)
                },
            )
        }
    }
    val list = rememberLazyListState()
    val lifted by remember { derivedStateOf { list.canScrollBackward } }
    val hairline by animateFloatAsState(if (lifted) 1f else 0f, tween(160), label = "hairline")
    val listed = listing as? Listing.Listed

    Scaffold(
        topBar = {
            Column {
                TopAppBar(
                    title = {
                        Column {
                            Text(stringResource(R.string.changes_title), style = MaterialTheme.typography.titleMedium)
                            listed?.let { Totals(it) }
                        }
                    },
                    navigationIcon = {
                        IconButton(onClick = onBack) {
                            Icon(painterResource(Icons.drawable.ic_arrow_left), stringResource(R.string.session_back))
                        }
                    },
                    actions = {
                        if (listed?.refreshing == true) {
                            CircularProgressIndicator(
                                Modifier.padding(horizontal = 14.dp).size(18.dp),
                                strokeWidth = 2.dp,
                            )
                        } else {
                            IconButton(onClick = model::refresh, enabled = listing !is Listing.Asking) {
                                Icon(
                                    painterResource(Icons.drawable.ic_refresh_cw),
                                    stringResource(R.string.changes_refresh),
                                )
                            }
                        }
                    },
                    colors =
                        TopAppBarDefaults.topAppBarColors(
                            containerColor = MaterialTheme.colorScheme.background,
                            scrolledContainerColor = MaterialTheme.colorScheme.background,
                        ),
                )
                HorizontalDivider(
                    Modifier.graphicsLayer { alpha = hairline },
                    color = MaterialTheme.colorScheme.outlineVariant,
                )
            }
        },
        bottomBar = {
            val summary = row
            // Only a worktree of its own lands, until the session ends for good.
            if (summary?.workspaceMode == WorkspaceMode.Worktree && closed == null && listed != null) {
                EndBar(
                    running = summary.liveness != Liveness.Dead,
                    landsOn = summary.landsOn,
                    ending = ending,
                    enabled = ending == Ending.Idle && !listed.refreshing,
                    onShutDown = model::shutDown,
                    onLand = model::composeLand,
                    onDiscard = model::lookToDiscard,
                )
            }
        },
        snackbarHost = { SnackbarHost(snackbar) },
        containerColor = MaterialTheme.colorScheme.background,
    ) { padding ->
        Box(Modifier.padding(padding).fillMaxSize()) {
            val ended = closed
            val shown = listing
            if (shown is Listing.Failed && ended is Closed.Discarded) {
                // Its changes went with its worktree.
                ClosedNote(ended, Modifier.padding(16.dp))
            } else {
                when (shown) {
                    Listing.Asking ->
                        CircularProgressIndicator(Modifier.align(Alignment.Center).size(28.dp), strokeWidth = 2.5.dp)
                    is Listing.Failed ->
                        EmptyState(Icons.drawable.ic_file_diff, shown.why.describe(LocalResources.current))
                    is Listing.Listed ->
                        if (shown.changes.files.isEmpty()) {
                            Column(
                                Modifier.fillMaxSize().padding(16.dp),
                                verticalArrangement = Arrangement.spacedBy(12.dp),
                            ) {
                                ended?.let { ClosedNote(it) }
                                landed?.let { LandedCard(it) }
                                if (direct) DirectNote()
                                EmptyState(Icons.drawable.ic_file_diff, stringResource(R.string.changes_none))
                            }
                        } else {
                            Files(shown, open, Tops(ended, landed, direct), list, model) { at, path ->
                                onView(FileSource.Revision(session, at, path))
                            }
                        }
                }
            }
        }
    }
    when (val now = ending) {
        is Ending.Composing -> {
            val message by model.message.collectAsStateWithLifecycle()
            val integrate by model.integrate.collectAsStateWithLifecycle()
            LandSheet(
                composing = now,
                message = message.orEmpty(),
                onMessage = { model.message.value = it },
                landsOn = row?.landsOn,
                integrate = integrate,
                onIntegrate = { model.integrate.value = it },
                onLand = model::land,
                onDismiss = model::dismiss,
            )
        }
        is Ending.Confirming -> DiscardDialog(now, onDiscard = model::discard, onDismiss = model::dismiss)
        Ending.Idle, Ending.Looking -> {}
    }
}

/** What shows above the files: how the session ended, what the last land did, whose edits these are. */
private data class Tops(
    val closed: Closed?,
    val landed: Landing?,
    val direct: Boolean,
)

/** "12 files · +340 −25 · since 1a2b3c4". */
@Composable
private fun Totals(listed: Listing.Listed) {
    val changes = listed.changes
    val files = pluralStringResource(R.plurals.changes_files, changes.totalFiles, changes.totalFiles)
    Text(
        "$files · +${changes.added} −${changes.removed} · " +
            stringResource(R.string.changes_since, changes.base.take(SHORT_ID)),
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
}

private const val SHORT_ID = 7

@Composable
private fun Files(
    listed: Listing.Listed,
    open: Map<String, PatchState>,
    tops: Tops,
    list: LazyListState,
    model: ChangesViewModel,
    onView: (at: String, path: String) -> Unit,
) {
    val files = listed.changes.files
    // The next page as the end comes near, not when it is reached.
    LaunchedEffect(list, listed.changes.more) {
        if (!listed.changes.more) return@LaunchedEffect
        snapshotFlow {
            list.layoutInfo.visibleItemsInfo
                .lastOrNull()
                ?.index ?: 0
        }.map { it >= list.layoutInfo.totalItemsCount - NEAR_END }
            .distinctUntilChanged()
            .collect { near -> if (near) model.more() }
    }
    LazyColumn(
        state = list,
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 24.dp),
    ) {
        tops.closed?.let { item(key = "top:closed") { ClosedNote(it, Modifier.padding(bottom = 12.dp)) } }
        tops.landed?.let { item(key = "top:landed") { LandedCard(it, Modifier.padding(bottom = 12.dp)) } }
        if (tops.direct) item(key = "top:direct") { DirectNote(Modifier.padding(bottom = 12.dp)) }
        // Typed, so no file name can be taken for a heading.
        itemsIndexed(files, key = { _, file -> "file:" + file.path }) { i, file ->
            CardRow(first = i == 0, last = i == files.lastIndex && !listed.changes.more) {
                FileRow(file, open[file.path], onClick = { model.toggle(file) }) {
                    // As reviewed: a deleted file as it was at the base.
                    val at = if (file.kind == FileKind.Deleted) listed.changes.base else listed.changes.at
                    onView(at, file.path)
                }
            }
        }
        if (listed.changes.more || listed.moreFailed != null) {
            item(key = "end:more") {
                Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                    val failed = listed.moreFailed
                    if (failed != null) {
                        Text(
                            stringResource(R.string.changes_more_failed, failed.describe(LocalResources.current)),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error,
                            modifier = Modifier.clickable(onClick = model::more),
                        )
                    } else {
                        CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                    }
                }
            }
        }
    }
}

@Composable
private fun DirectNote(modifier: Modifier = Modifier) {
    Text(
        stringResource(R.string.changes_direct),
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = modifier,
    )
}

/** One file: what happened to it, its name and folder, its counts; open, its patch below. */
@Composable
private fun FileRow(
    file: FileChange,
    shown: PatchState?,
    onClick: () -> Unit,
    onView: () -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    val colors = Tokens.colors
    Column(Modifier.animateContentSize()) {
        Row(
            Modifier
                .fillMaxWidth()
                .heightIn(min = 56.dp)
                .clickable(onClick = onClick)
                .padding(horizontal = 16.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            KindBadge(file.kind)
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Text(
                    file.path.substringAfterLast('/'),
                    style = MaterialTheme.typography.bodyLarge,
                    maxLines = 1,
                    overflow = TextOverflow.MiddleEllipsis,
                )
                val folder = file.path.substringBeforeLast('/', "")
                val from = file.from
                val under =
                    when {
                        from != null -> stringResource(R.string.changes_from, from)
                        else -> folder
                    }
                if (under.isNotEmpty()) {
                    Text(
                        under,
                        style = MaterialTheme.typography.bodySmall,
                        color = scheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.StartEllipsis,
                    )
                }
                file.was?.let { was ->
                    Text(
                        "${entryName(was)} → ${entryName(file.entry)}",
                        style = MaterialTheme.typography.bodySmall,
                        color = scheme.tertiary,
                    )
                }
            }
            Spacer(Modifier.width(12.dp))
            Counts(file, colors.added, colors.removed)
            Spacer(Modifier.width(6.dp))
            val turn by animateFloatAsState(if (shown != null) 90f else 0f, tween(160), label = "turn")
            Icon(
                painterResource(Icons.drawable.ic_chevron_right),
                null,
                Modifier.size(16.dp).rotate(turn),
                tint = scheme.outline,
            )
        }
        if (shown != null) PatchBlock(file, shown, onView)
    }
}

/** "+12 −3" in the diff's colours, or what the file is when lines do not apply. */
@Composable
private fun Counts(
    file: FileChange,
    added: Color,
    removed: Color,
) {
    val plus = file.added
    val minus = file.removed
    if (plus == null || minus == null) {
        Text(
            stringResource(
                if (file.entry ==
                    FileEntry.Submodule
                ) {
                    R.string.changes_submodule
                } else {
                    R.string.changes_binary
                },
            ),
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        return
    }
    Row {
        if (plus > 0 || minus == 0L) Text("+$plus", style = CodeStyle, color = added)
        if (plus > 0 && minus > 0) Spacer(Modifier.width(6.dp))
        if (minus > 0) Text("−$minus", style = CodeStyle, color = removed)
    }
}

/** A letter for what happened to the file, as git writes it, named for screen readers. */
@Composable
private fun KindBadge(kind: FileKind) {
    val colors = Tokens.colors
    val scheme = MaterialTheme.colorScheme
    val (letter, tint, name) =
        when (kind) {
            FileKind.Added -> Triple("A", colors.added, R.string.kind_added)
            FileKind.Modified -> Triple("M", scheme.primary, R.string.kind_modified)
            FileKind.Deleted -> Triple("D", colors.removed, R.string.kind_deleted)
            FileKind.Renamed -> Triple("R", scheme.tertiary, R.string.kind_renamed)
            FileKind.Copied -> Triple("C", scheme.tertiary, R.string.kind_copied)
            FileKind.TypeChanged -> Triple("T", scheme.tertiary, R.string.kind_type_changed)
        }
    val said = stringResource(name)
    Box(
        Modifier
            .size(24.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(tint.copy(alpha = 0.14f))
            .semantics { contentDescription = said },
        contentAlignment = Alignment.Center,
    ) {
        Text(letter, style = CodeStyle, color = tint)
    }
}

@Composable
private fun entryName(entry: FileEntry) =
    stringResource(
        when (entry) {
            FileEntry.File -> R.string.entry_file
            FileEntry.Executable -> R.string.entry_executable
            FileEntry.Symlink -> R.string.entry_symlink
            FileEntry.Submodule -> R.string.entry_submodule
        },
    )

/** An open file's patch: its hunks in the diff's colours, [PATCH_LINES] at a time. */
@Composable
private fun PatchBlock(
    file: FileChange,
    shown: PatchState,
    onView: () -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    val colors = Tokens.colors
    Column(
        Modifier
            .fillMaxWidth()
            .padding(start = 12.dp, end = 12.dp, bottom = 12.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(colors.codeBackground),
    ) {
        when (shown) {
            PatchState.Fetching ->
                CircularProgressIndicator(Modifier.padding(12.dp).size(16.dp), strokeWidth = 2.dp)
            is PatchState.Failed ->
                PatchNote(stringResource(R.string.changes_patch_failed, shown.why), scheme.error)
            is PatchState.Ready -> {
                val lines = remember(shown.patch) { hunks(shown.patch.text) }
                if (lines.isEmpty()) {
                    val why =
                        when {
                            file.added == null && file.entry != FileEntry.Submodule -> R.string.changes_binary_note
                            file.was != null -> R.string.changes_mode_only
                            else -> R.string.changes_no_lines
                        }
                    PatchNote(stringResource(why), scheme.onSurfaceVariant)
                    ViewFile(onView)
                    return@Column
                }
                var limit by rememberSaveable(file.path) { mutableIntStateOf(PATCH_LINES) }
                val text = remember(lines, limit, colors, scheme) { patchText(lines.take(limit), colors, scheme) }
                Text(
                    text,
                    style = CodeStyle,
                    softWrap = false,
                    modifier = Modifier.horizontalScroll(rememberScrollState()).padding(10.dp),
                )
                val left = lines.size - limit
                if (left > 0) {
                    Text(
                        pluralStringResource(R.plurals.diff_more, minOf(left, PATCH_LINES), minOf(left, PATCH_LINES)),
                        style = MaterialTheme.typography.labelMedium,
                        color = scheme.primary,
                        modifier =
                            Modifier
                                .fillMaxWidth()
                                .clickable { limit += PATCH_LINES }
                                .padding(horizontal = 10.dp, vertical = 8.dp),
                    )
                } else if (shown.patch.cut) {
                    PatchNote(stringResource(R.string.changes_cut), scheme.onSurfaceVariant)
                }
                ViewFile(onView)
            }
        }
    }
}

/** Opens the whole file as it was reviewed. */
@Composable
private fun ViewFile(onView: () -> Unit) =
    Text(
        stringResource(R.string.changes_view_file),
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.fillMaxWidth().clickable(onClick = onView).padding(horizontal = 10.dp, vertical = 8.dp),
    )

@Composable
private fun PatchNote(
    text: String,
    color: Color,
) {
    Text(
        text,
        style = MaterialTheme.typography.bodySmall,
        color = color,
        modifier = Modifier.padding(12.dp),
    )
}
