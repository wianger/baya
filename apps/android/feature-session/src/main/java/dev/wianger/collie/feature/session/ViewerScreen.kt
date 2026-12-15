package dev.wianger.collie.feature.session

import android.content.ClipData
import android.content.Context
import android.graphics.Bitmap
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.rememberScrollableState
import androidx.compose.foundation.gestures.scrollable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.toClipEntry
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.core.content.edit
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Draft
import dev.wianger.collie.core.FileContent
import dev.wianger.collie.core.FileRead
import dev.wianger.collie.core.FileRef
import dev.wianger.collie.core.FileSource
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Mention
import dev.wianger.collie.ui.CodeRun
import dev.wianger.collie.ui.CodeSource
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.EmptyState
import dev.wianger.collie.ui.LocalCodeHighlighter
import dev.wianger.collie.ui.Markdown
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.roundToInt
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** Opens a file in the viewer, at a line when given; `null` where nothing can open one. */
val LocalOpenFile = androidx.compose.runtime.staticCompositionLocalOf<((FileSource, Int?) -> Unit)?> { null }

/** Where a viewer stands. */
sealed interface Viewing {
    data object Loading : Viewing

    data class Failed(
        val why: String,
    ) : Viewing

    data class Shown(
        val read: FileRead,
        /** The line this read was asked to hold, if one was. */
        val asked: Int? = null,
    ) : Viewing
}

/** Reads one file of [host] for a viewer, around [line] when given; [session] is where it was opened from. */
class ViewerViewModel(
    private val collie: Collie,
    val host: String,
    val source: FileSource,
    val line: Int?,
    val session: String?,
) : ViewModel() {
    private val viewing = MutableStateFlow<Viewing>(Viewing.Loading)
    val state: StateFlow<Viewing> = viewing.asStateFlow()

    init {
        load(line)
    }

    private val said = MutableStateFlow<String?>(null)

    /** What a jump that failed came to, once, while the window it left stays. */
    val notice: StateFlow<String?> = said.asStateFlow()

    fun noticed() {
        said.value = null
    }

    /** Reads it again, around [around]: a line past the window read so far, or as it is now. */
    fun load(around: Int? = line) {
        // A jump keeps the window it leaves until the new one comes.
        val was = viewing.value as? Viewing.Shown
        if (was == null || around == null) viewing.value = Viewing.Loading
        viewModelScope.launch {
            when (val got = collie.readFile(host, source, around)) {
                is Got.Ok -> viewing.value = Viewing.Shown(got.value, around)
                is Got.Failed ->
                    if (was != null && around != null) {
                        said.value = got.why
                    } else {
                        viewing.value = Viewing.Failed(got.why)
                    }
            }
        }
    }

    /** A terminal image as its terminal drew it: shown while the original comes, and kept if it cannot. */
    val preview: android.graphics.Bitmap? = collie.preview(host, source)

    /** The file this copy is of, as it is now. */
    val current: FileSource? get() = (source as? FileSource.Captured)?.let { collie.captured(it)?.current }

    /** What a prompt mentions for this file, if a session can. */
    private val mentionable: FileRef? get() =
        when (val s = current ?: source) {
            is FileSource.Workspace -> FileRef.Workspace(s.root, s.path)
            is FileSource.Absolute -> FileRef.Absolute(s.path)
            // Its path is the workspace's, which is the repository's.
            is FileSource.Revision -> FileRef.Workspace(0, s.path)
            is FileSource.Captured, is FileSource.TermImage -> null
        }

    val canMention: Boolean get() = session != null && mentionable != null

    /** Adds "@file (lines)" to [session]'s composer: the file, and which of its [lines] are meant. */
    fun mention(lines: String): Boolean {
        val session = session ?: return false
        val file = mentionable ?: return false
        val shown = "@${source.name}"
        collie.addToComposer(host, session, Draft("$shown ($lines) ", listOf(Mention(0, shown.length, file))))
        return true
    }
}

/**
 * A file of a host: text with its lines numbered and highlighted, searched and gone through by
 * line; Markdown rendered; an image to zoom; a binary described. Opened at [line], that line
 * shows a third of the way down, tinted.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ViewerScreen(
    collie: Collie,
    host: String,
    source: FileSource,
    line: Int?,
    session: String?,
    onBack: () -> Unit,
    onOpen: (FileSource) -> Unit,
) {
    val model = viewModel(key = "view/$host/$source/$line") { ViewerViewModel(collie, host, source, line, session) }
    val state by model.state.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    val shown = state as? Viewing.Shown
    val text = (shown?.read?.content as? FileContent.Text)
    val markdown = text != null && source.name.substringAfterLast('.', "").lowercase() in MARKDOWN
    val prefs = LocalContext.current.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    val kind = source.name.substringAfterLast('.', "").lowercase()
    var wrap by rememberSaveable { mutableStateOf(prefs.getBoolean("wrap.$kind", kind in WRAPPED)) }
    var rendered by rememberSaveable { mutableStateOf(true) }
    var searching by rememberSaveable { mutableStateOf(false) }
    var query by rememberSaveable { mutableStateOf("") }
    var goingTo by rememberSaveable { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    val copied = stringResource(R.string.viewer_copied)

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    if (searching) {
                        SearchField(query, { query = it })
                    } else {
                        Column {
                            Text(
                                source.name,
                                style = MaterialTheme.typography.titleMedium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                subtitle(source),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.StartEllipsis,
                            )
                        }
                    }
                },
                navigationIcon = {
                    IconButton(onClick = {
                        if (searching) {
                            searching = false
                            query = ""
                        } else {
                            onBack()
                        }
                    }) {
                        Icon(painterResource(Icons.drawable.ic_arrow_left), stringResource(R.string.session_back))
                    }
                },
                actions = {
                    (shown?.read?.content as? FileContent.Image)?.let { ImageActions(it, source.name, snackbar) }
                    if (text != null && !searching && !(markdown && rendered)) {
                        IconButton(onClick = { searching = true }) {
                            Icon(painterResource(Icons.drawable.ic_search), stringResource(R.string.viewer_find))
                        }
                    }
                    if (markdown) {
                        IconButton(onClick = { rendered = !rendered }) {
                            Icon(
                                painterResource(if (rendered) Icons.drawable.ic_code else Icons.drawable.ic_eye),
                                stringResource(if (rendered) R.string.viewer_source else R.string.viewer_rendered),
                            )
                        }
                    }
                    Box {
                        IconButton(onClick = { menu = true }) {
                            Icon(
                                painterResource(Icons.drawable.ic_ellipsis_vertical),
                                stringResource(R.string.viewer_more),
                            )
                        }
                        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                            if (text != null && !(markdown && rendered)) {
                                DropdownMenuItem(
                                    text = { Text(stringResource(R.string.viewer_wrap)) },
                                    leadingIcon = { Icon(painterResource(Icons.drawable.ic_wrap_text), null) },
                                    trailingIcon = { if (wrap) Icon(painterResource(Icons.drawable.ic_check), null) },
                                    onClick = {
                                        wrap = !wrap
                                        prefs.edit { putBoolean("wrap.$kind", wrap) }
                                        menu = false
                                    },
                                )
                                DropdownMenuItem(
                                    text = { Text(stringResource(R.string.viewer_go_to_line)) },
                                    leadingIcon = { Icon(painterResource(Icons.drawable.ic_hash), null) },
                                    onClick = {
                                        goingTo = true
                                        menu = false
                                    },
                                )
                            }
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.viewer_copy_path)) },
                                leadingIcon = { Icon(painterResource(Icons.drawable.ic_copy), null) },
                                onClick = {
                                    menu = false
                                    scope.launch {
                                        clipboard.setClipEntry(ClipData.newPlainText("path", source.path).toClipEntry())
                                    }
                                },
                            )
                            model.current?.let { current ->
                                DropdownMenuItem(
                                    text = { Text(stringResource(R.string.viewer_open_current)) },
                                    leadingIcon = { Icon(painterResource(Icons.drawable.ic_file_text), null) },
                                    onClick = {
                                        menu = false
                                        onOpen(current)
                                    },
                                )
                            }
                        }
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        val notice by model.notice.collectAsStateWithLifecycle()
        LaunchedEffect(notice) {
            notice?.let {
                model.noticed()
                snackbar.showSnackbar(it)
            }
        }
        Box(Modifier.padding(padding).fillMaxSize()) {
            val preview = model.preview
            if (preview != null) {
                val read = (state as? Viewing.Shown)?.read?.content as? FileContent.Image
                ImageView(
                    preview = preview,
                    original = read?.bytes,
                    loading = state is Viewing.Loading,
                    failed = (state as? Viewing.Failed)?.why,
                    onRetry = { model.load() },
                )
                return@Box
            }
            when (val s = state) {
                Viewing.Loading ->
                    CircularProgressIndicator(Modifier.align(Alignment.Center).size(28.dp), strokeWidth = 2.dp)
                is Viewing.Failed ->
                    Column(Modifier.fillMaxSize(), horizontalAlignment = Alignment.CenterHorizontally) {
                        EmptyState(Icons.drawable.ic_triangle_alert, s.why, Modifier.weight(1f))
                        TextButton(onClick = { model.load() }, Modifier.padding(bottom = 24.dp)) {
                            Text(stringResource(R.string.viewer_retry))
                        }
                    }
                is Viewing.Shown ->
                    when (val content = s.read.content) {
                        is FileContent.Text ->
                            if (markdown && rendered) {
                                val count = remember(content.text) { Lines(content.text).count }
                                Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
                                    Notes(s.read, content, model, count)
                                    Markdown(content.text, Modifier.padding(16.dp))
                                }
                            } else {
                                TextFile(
                                    model,
                                    s.read,
                                    content,
                                    asked = s.asked,
                                    wrap = wrap,
                                    query = if (searching) query else "",
                                    goingTo = goingTo,
                                    onGoneTo = { goingTo = false },
                                    onCopied = { scope.launch { snackbar.showSnackbar(copied) } },
                                    onMentioned = { message -> scope.launch { snackbar.showSnackbar(message) } },
                                )
                            }
                        is FileContent.Image ->
                            ImageView(
                                preview = null,
                                original = content.bytes,
                                loading = false,
                                failed = null,
                                onRetry = {},
                            )
                        is FileContent.Binary ->
                            EmptyState(
                                Icons.drawable.ic_file_text,
                                stringResource(
                                    R.string.viewer_binary,
                                    content.mime ?: stringResource(R.string.viewer_binary_kind),
                                    s.read.size?.let { size(it) } ?: "?",
                                ),
                            )
                    }
            }
        }
    }
}

/** Kinds shown rendered, with their source a tap away. */
private val MARKDOWN = setOf("md", "markdown")

/** Kinds whose long lines wrap until the user says otherwise. */
private val WRAPPED = MARKDOWN + setOf("log", "txt")

private const val PREFS = "viewer"

@Composable
private fun subtitle(source: FileSource): String =
    when (source) {
        is FileSource.Revision -> stringResource(R.string.viewer_revision, source.at.take(8), source.path)
        is FileSource.Captured -> stringResource(R.string.viewer_captured)
        is FileSource.TermImage -> stringResource(R.string.viewer_terminal_image)
        else -> source.path
    }

@Composable
private fun SearchField(
    query: String,
    onQuery: (String) -> Unit,
) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    TextField(
        query,
        onQuery,
        Modifier.fillMaxWidth().focusRequester(focus),
        placeholder = { Text(stringResource(R.string.viewer_find_hint)) },
        singleLine = true,
        textStyle = MaterialTheme.typography.bodyLarge,
        colors =
            TextFieldDefaults.colors(
                focusedContainerColor = Color.Transparent,
                unfocusedContainerColor = Color.Transparent,
                focusedIndicatorColor = Color.Transparent,
                unfocusedIndicatorColor = Color.Transparent,
            ),
    )
}

/** What the reading said beside the text: changed while read, or only a window of it. */
@Composable
private fun Notes(
    read: FileRead,
    text: FileContent.Text,
    model: ViewerViewModel,
    lines: Int = 0,
) {
    val notes =
        buildList {
            if (read.changed) add(stringResource(R.string.viewer_changed) to { model.load() })
            if (text.cut || text.firstLine > 1) {
                add(stringResource(R.string.viewer_window, text.firstLine, text.firstLine + lines - 1) to null)
            }
        }
    for ((note, action) in notes) {
        Row(
            Modifier
                .fillMaxWidth()
                .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                .padding(horizontal = 16.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                note,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.weight(1f),
            )
            if (action != null) TextButton(onClick = action) { Text(stringResource(R.string.viewer_reload)) }
        }
    }
}

/**
 * A text file, one lazy item a line under a fixed gutter: unwrapped, every line scrolls sideways
 * together; a long press picks lines to copy or mention.
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun TextFile(
    model: ViewerViewModel,
    read: FileRead,
    content: FileContent.Text,
    asked: Int?,
    wrap: Boolean,
    query: String,
    goingTo: Boolean,
    onGoneTo: () -> Unit,
    onCopied: () -> Unit,
    onMentioned: (String) -> Unit,
) {
    val lines = remember(content.text) { Lines(content.text) }
    val first = content.firstLine
    val highlighter = LocalCodeHighlighter.current
    val name = model.source.name
    // Highlighted once, whole (so a string or comment across lines is right), off the main thread.
    val runs by produceState<Array<List<CodeRun>>?>(null, content.text, highlighter) {
        value =
            highlighter?.let { h ->
                withContext(Dispatchers.Default) { runsByLine(lines, h.runs(content.text, CodeSource.File(name))) }
            }
    }
    val outside = stringResource(R.string.viewer_line_unavailable)
    val colors = Tokens.colors
    val found = remember(lines, query) { find(lines, query) }
    var current by remember(found) { mutableStateOf(0) }
    // The line this window was read for: the route's at first, then each jump's.
    val wanted = asked ?: model.line
    var target by rememberSaveable(wanted, first) {
        mutableStateOf(wanted?.takeIf { it in first until first + lines.count })
    }
    var picked by rememberSaveable { mutableStateOf<Pair<Int, Int>?>(null) }
    val list = rememberLazyListState()
    val haptics = LocalHapticFeedback.current
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    val measurer = rememberTextMeasurer()
    val density = LocalDensity.current
    val digits = (first + lines.count - 1).toString().length
    val advance =
        remember(measurer) {
            measurer
                .measure("0", CodeStyle)
                .size.width
                .toFloat()
        }
    val gutter = with(density) { (advance * digits).toDp() + 20.dp }
    val wide = remember(lines) { widest(lines) }
    val mentioned = stringResource(R.string.viewer_mentioned)

    LaunchedEffect(target) { target?.let { centre(list, it - first) } }
    // Asked for a line the file does not reach: said, the window as it came.
    LaunchedEffect(wanted, first) {
        if (wanted != null && wanted >= first + lines.count && !content.cut) onMentioned(outside.format(wanted))
    }
    LaunchedEffect(found, current) { found.getOrNull(current)?.let { centre(list, it.line) } }

    Column(Modifier.fillMaxSize()) {
        Notes(read, content, model, lines.count)
        if (query.isNotEmpty()) {
            FindBar(found.size, current, { current = (current + found.size - 1) % found.size }) {
                current = (current + 1) % found.size
            }
        }
        BoxWithConstraints(Modifier.weight(1f).fillMaxWidth()) {
            // Unwrapped, the list stays the view's width, however long a line: every row is
            // moved across by one offset, and draws only the pieces of its line in view.
            val gutterPx = with(density) { gutter.toPx() }
            val most = maxOf(0f, gutterPx + advance * wide + with(density) { 32.dp.toPx() } - constraints.maxWidth)
            var across by remember(lines) { mutableFloatStateOf(0f) }
            val sideways =
                rememberScrollableState { delta ->
                    val was = across
                    across = (across - delta).coerceIn(0f, most)
                    was - across
                }
            val body =
                if (wrap) {
                    Modifier.fillMaxSize()
                } else {
                    Modifier.fillMaxSize().scrollable(sideways, Orientation.Horizontal)
                }
            Box(body) {
                LazyColumn(state = list, modifier = Modifier.fillMaxSize()) {
                    items(lines.count, key = { it }) { i ->
                        val number = first + i
                        val inPick = picked?.let { (a, b) -> number in minOf(a, b)..maxOf(a, b) } == true
                        val tint =
                            when {
                                inPick -> MaterialTheme.colorScheme.primary.copy(alpha = 0.16f)
                                number == target -> MaterialTheme.colorScheme.tertiary.copy(alpha = 0.14f)
                                else -> Color.Transparent
                            }
                        val here = found.filter { it.line == i }
                        val shown =
                            remember(lines, runs, colors.code, here, current) {
                                val builder = AnnotatedString.Builder(lines[i])
                                runs
                                    ?.getOrNull(
                                        i,
                                    )?.forEach { builder.addStyle(colors.code.style(it.kind), it.start, it.end) }
                                here.forEach { f ->
                                    val now = found.getOrNull(current) == f
                                    builder.addStyle(
                                        SpanStyle(background = if (now) FOUND_NOW else FOUND),
                                        f.start,
                                        f.end,
                                    )
                                }
                                builder.toAnnotatedString()
                            }
                        Box(
                            Modifier
                                .fillMaxWidth()
                                .clipToBounds()
                                .background(tint)
                                .combinedClickable(
                                    onClick = { picked = picked?.let { (a, _) -> a to number } },
                                    onLongClick = {
                                        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                        picked = number to number
                                    },
                                ),
                        ) {
                            if (wrap) {
                                Text(
                                    shown,
                                    style = CodeStyle,
                                    modifier = Modifier.padding(start = gutter, end = 16.dp, top = 1.dp, bottom = 1.dp),
                                )
                            } else {
                                val slices = remember(shown) { Slices(shown.text) }
                                // The piece at the view's left edge and the two after it: more than a screen.
                                val piece by remember(slices) { derivedStateOf { slices.at(across / advance) } }
                                val end = minOf(piece + 3, slices.count)
                                val part =
                                    remember(shown, piece) {
                                        shown.subSequence(slices.chars[piece], slices.chars[end])
                                    }
                                Text(
                                    part,
                                    style = CodeStyle,
                                    softWrap = false,
                                    maxLines = 1,
                                    modifier =
                                        Modifier
                                            .wrapContentWidth(Alignment.Start, unbounded = true)
                                            .offset {
                                                val x = gutterPx + slices.cells[piece] * advance - across
                                                IntOffset(x.roundToInt(), 0)
                                            }.padding(top = 1.dp, bottom = 1.dp),
                                )
                            }
                            Text(
                                number.toString(),
                                style = CodeStyle,
                                color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f),
                                maxLines = 1,
                                modifier =
                                    Modifier
                                        .width(gutter)
                                        .background(
                                            MaterialTheme.colorScheme.surface.copy(
                                                alpha =
                                                    if (tint ==
                                                        Color.Transparent
                                                    ) {
                                                        1f
                                                    } else {
                                                        0f
                                                    },
                                            ),
                                        ).padding(start = 8.dp, end = 12.dp, top = 1.dp),
                            )
                        }
                    }
                }
            }
        }
        picked?.let { (a, b) ->
            val (from, to) = minOf(a, b) to maxOf(a, b)
            val label =
                if (from == to) {
                    stringResource(R.string.viewer_line, from)
                } else {
                    stringResource(R.string.viewer_lines, from, to)
                }
            PickedBar(
                label,
                onCopy = {
                    val text = (from..to).joinToString("\n") { lines[it - first] }
                    scope.launch { clipboard.setClipEntry(ClipData.newPlainText("lines", text).toClipEntry()) }
                    picked = null
                    onCopied()
                },
                onMention =
                    if (model.canMention) {
                        {
                            if (model.mention(label.lowercaseFirst())) onMentioned(mentioned)
                            picked = null
                        }
                    } else {
                        null
                    },
                onClose = { picked = null },
            )
        }
    }
    if (goingTo) {
        GoToLine(
            onGo = { n ->
                onGoneTo()
                when {
                    n in first until first + lines.count -> target = n
                    content.cut || first > 1 -> model.load(n)
                    else -> onMentioned(outside.format(n))
                }
            },
            onDismiss = onGoneTo,
        )
    }
}

private fun String.lowercaseFirst() = replaceFirstChar { it.lowercase() }

private val FOUND = Color(0x55FFD54F)
private val FOUND_NOW = Color(0xCCFFB300)

/** Brings item [index] a third of the way down the list. */
private suspend fun centre(
    list: LazyListState,
    index: Int,
) {
    if (index < 0) return
    list.scrollToItem(index)
    val visible = list.layoutInfo.visibleItemsInfo.size
    list.scrollToItem(maxOf(0, index - visible / 3))
}

@Composable
private fun FindBar(
    count: Int,
    current: Int,
    onPrevious: () -> Unit,
    onNext: () -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainer).padding(start = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            if (count == 0) {
                stringResource(R.string.viewer_found_none)
            } else {
                stringResource(R.string.viewer_found, current + 1, count) + if (count == MOST_FOUND) "+" else ""
            },
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.weight(1f),
        )
        IconButton(onClick = onPrevious, enabled = count > 0) {
            Icon(painterResource(Icons.drawable.ic_chevron_up), stringResource(R.string.viewer_previous))
        }
        IconButton(onClick = onNext, enabled = count > 0) {
            Icon(painterResource(Icons.drawable.ic_chevron_down), stringResource(R.string.viewer_next))
        }
    }
}

@Composable
private fun PickedBar(
    label: String,
    onCopy: () -> Unit,
    onMention: (() -> Unit)?,
    onClose: () -> Unit,
) {
    Surface(tonalElevation = 3.dp) {
        Row(
            Modifier.fillMaxWidth().padding(start = 16.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(label, style = MaterialTheme.typography.labelLarge, modifier = Modifier.weight(1f))
            IconButton(onClick = onCopy) {
                Icon(painterResource(Icons.drawable.ic_copy), stringResource(R.string.viewer_copy))
            }
            if (onMention != null) {
                IconButton(onClick = onMention) {
                    Icon(painterResource(Icons.drawable.ic_at_sign), stringResource(R.string.viewer_mention))
                }
            }
            IconButton(onClick = onClose) {
                Icon(painterResource(Icons.drawable.ic_x), stringResource(R.string.viewer_unpick))
            }
        }
    }
}

@Composable
private fun GoToLine(
    onGo: (Int) -> Unit,
    onDismiss: () -> Unit,
) {
    var typed by remember { mutableStateOf("") }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    val go: () -> Unit = {
        typed.toIntOrNull()?.takeIf { it > 0 }?.let(onGo)
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.viewer_go_to_line)) },
        text = {
            OutlinedTextField(
                typed,
                { value -> typed = value.filter(Char::isDigit).take(9) },
                Modifier.focusRequester(focus),
                label = { Text(stringResource(R.string.viewer_line_hint)) },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Go),
                keyboardActions = KeyboardActions(onGo = { go() }),
            )
        },
        confirmButton = {
            TextButton(onClick = { go() }, enabled = typed.isNotEmpty()) { Text(stringResource(R.string.viewer_go)) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.viewer_cancel)) } },
    )
}

private fun size(bytes: Long): String =
    when {
        bytes < 1024 -> "$bytes B"
        bytes < 1024 * 1024 -> "%.1f KiB".format(bytes / 1024.0)
        else -> "%.1f MiB".format(bytes / (1024.0 * 1024.0))
    }
