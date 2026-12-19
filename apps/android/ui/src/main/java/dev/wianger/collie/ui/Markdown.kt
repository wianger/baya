package dev.wianger.collie.ui

import android.content.ClipData
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.commonmark.ext.autolink.AutolinkExtension
import org.commonmark.ext.gfm.strikethrough.Strikethrough
import org.commonmark.ext.gfm.strikethrough.StrikethroughExtension
import org.commonmark.ext.gfm.tables.TableBlock
import org.commonmark.ext.gfm.tables.TableBody
import org.commonmark.ext.gfm.tables.TableCell
import org.commonmark.ext.gfm.tables.TableHead
import org.commonmark.ext.gfm.tables.TableRow
import org.commonmark.ext.gfm.tables.TablesExtension
import org.commonmark.ext.task.list.items.TaskListItemMarker
import org.commonmark.ext.task.list.items.TaskListItemsExtension
import org.commonmark.node.AbstractVisitor
import org.commonmark.node.BlockQuote
import org.commonmark.node.BulletList
import org.commonmark.node.Code
import org.commonmark.node.Document
import org.commonmark.node.Emphasis
import org.commonmark.node.FencedCodeBlock
import org.commonmark.node.HardLineBreak
import org.commonmark.node.Heading
import org.commonmark.node.HtmlBlock
import org.commonmark.node.HtmlInline
import org.commonmark.node.IndentedCodeBlock
import org.commonmark.node.Link
import org.commonmark.node.LinkReferenceDefinition
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.StrongEmphasis
import org.commonmark.node.ThematicBreak
import org.commonmark.parser.IncludeSourceSpans
import org.commonmark.parser.Parser
import org.commonmark.node.Image as MdImage
import org.commonmark.node.ListBlock as CmListBlock
import org.commonmark.node.Text as MdText

private val parser: Parser =
    Parser
        .builder()
        .extensions(
            listOf(
                TablesExtension.create(),
                StrikethroughExtension.create(),
                AutolinkExtension.create(),
                TaskListItemsExtension.create(),
            ),
        ).includeSourceSpans(IncludeSourceSpans.BLOCKS)
        .build()

internal fun parseMarkdown(text: String): Document = parsed(literalPaths(text))

/** [written] parsed as it is: the text after [literalPaths]. */
private fun parsed(written: String): Document = parser.parse(written) as Document

/** The same parser, telling where each piece of prose came from. */
private val spanParser: Parser =
    Parser
        .builder()
        .extensions(
            listOf(
                TablesExtension.create(),
                StrikethroughExtension.create(),
                AutolinkExtension.create(),
                TaskListItemsExtension.create(),
            ),
        ).includeSourceSpans(IncludeSourceSpans.BLOCKS_AND_INLINES)
        .build()

/**
 * [text] with each mark of the Windows paths in its prose escaped, so they
 * show as written: `C:\Users\x\.pi` would lose the backslash before `.`
 * as an escape, and `\_a_` would be emphasis. A path is a drive (`C:\`)
 * or a share (`\\host\`) and runs to whitespace, or past a space into a
 * word that has a backslash too. Only paths that start in prose: code,
 * link destinations and escapes elsewhere are left as written. The same
 * rule as the desktop's, checked against the same cases.
 */
internal fun literalPaths(text: String): String {
    val starts = pathStarts(text)
    if (starts.isEmpty()) return text
    val prose = mutableListOf<IntRange>()
    spanParser.parse(text).accept(
        object : AbstractVisitor() {
            override fun visit(text: MdText) {
                text.sourceSpans.forEach { prose += it.inputIndex until it.inputIndex + it.length }
            }
        },
    )
    val out = StringBuilder(text.length + 8)
    var at = 0
    for (start in starts) {
        // A share's leading `\\` is one escape, told from its second char.
        if (start < at || prose.none { start in it || start + 1 in it }) continue
        val end = pathEnd(text, start)
        out.append(text, at, start)
        for (c in text.substring(start, end)) {
            if (c.code < 128 && c in ASCII_PUNCTUATION) out.append('\\')
            out.append(c)
        }
        at = end
    }
    return out.append(text, at, text.length).toString()
}

private const val ASCII_PUNCTUATION = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~"

private fun Char.isAsciiAlnum() = this in 'a'..'z' || this in 'A'..'Z' || this in '0'..'9'

/** Where paths may start: a drive letter before `:\`, or `\\` before a host, neither inside a word. */
private fun pathStarts(text: String): List<Int> =
    text.indices.filter { i ->
        val drive =
            (text[i] in 'a'..'z' || text[i] in 'A'..'Z') &&
                text.getOrNull(i + 1) == ':' &&
                text.getOrNull(i + 2) == '\\'
        val share = text[i] == '\\' && text.getOrNull(i + 1) == '\\' && text.getOrNull(i + 2)?.isAsciiAlnum() == true
        val inWord = i > 0 && (text[i - 1].isAsciiAlnum() || text[i - 1] == '\\')
        (drive || share) && !inWord
    }

private fun stops(c: Char) = c.isWhitespace() || c in "<>\"|*?`"

/** Where the path starting at [start] ends. */
private fun pathEnd(
    text: String,
    start: Int,
): Int {
    var end = start
    while (true) {
        while (end < text.length && !stops(text[end])) end++
        // A space, then a word with a backslash: still the path.
        if (text.getOrNull(end) != ' ') return end
        var word = end + 1
        while (word < text.length && !stops(text[word])) word++
        if (word == end + 1 || '\\' !in text.substring(end + 1, word)) return end
        end++
    }
}

/**
 * One top-level block of a document, the same as another when its source
 * and the document's link definitions are: as text streams in, only the
 * block still growing differs from the last parse, and only it is drawn
 * again.
 */
@Immutable
internal class Part(
    val node: Node,
    private val source: String,
    /** Link definitions reach any block, wherever they are. */
    private val definitions: String,
) {
    override fun equals(other: Any?) = other is Part && other.source == source && other.definitions == definitions

    override fun hashCode() = 31 * source.hashCode() + definitions.hashCode()
}

/** [text]'s top-level blocks, link definitions left out: they show nothing. */
internal fun parts(text: String): List<Part> {
    // The spans tell places in the text parsed, its paths escaped: the
    // sources are cut from that, never from [text].
    val written = literalPaths(text)
    val blocks = parsed(written).children().toList()

    fun source(node: Node): String {
        val spans = node.sourceSpans
        if (spans.isEmpty()) return ""
        val last = spans.last()
        return written.substring(spans.first().inputIndex, last.inputIndex + last.length)
    }
    val definitions = blocks.filterIsInstance<LinkReferenceDefinition>().joinToString("\n", transform = ::source)
    return blocks.filterNot { it is LinkReferenceDefinition }.map { Part(it, source(it), definitions) }
}

private val LINK_SCHEMES = listOf("https://", "http://", "mailto:")

/**
 * Where tapping a link may go: the web and mail. A relative path or a file:// URL names a file on
 * the host, which no app on the phone can open, so it stays text.
 */
internal fun linkTarget(destination: String): String? =
    destination.takeIf { d -> LINK_SCHEMES.any { d.startsWith(it, ignoreCase = true) } }

/**
 * Each column as wide as its widest cell asks, within [min, max]: a wider cell wraps. Rows may
 * hold fewer cells than the table has columns.
 */
internal fun columnWidths(
    rows: List<List<Int>>,
    min: Int,
    max: Int,
): IntArray {
    val widths = IntArray(rows.maxOfOrNull { it.size } ?: 0)
    for (row in rows) row.forEachIndexed { c, w -> widths[c] = maxOf(widths[c], w) }
    for (c in widths.indices) widths[c] = widths[c].coerceIn(min, max)
    return widths
}

private fun Node.children(): Sequence<Node> = generateSequence(firstChild) { it.next }

/** What inline text is drawn with besides its style. */
private data class InlineLook(
    val link: Color,
    val code: Color,
)

/** Agent text as it was meant: CommonMark with GFM tables, strikethrough, task lists and bare links. Selectable. */
@Composable
fun Markdown(
    text: String,
    modifier: Modifier = Modifier,
    style: TextStyle = MaterialTheme.typography.bodyMedium,
    // Selecting text that reflows with every token is no use, and keeping
    // a selection's place costs every frame: only once it is whole.
    selectable: Boolean = true,
) {
    // Parsed here the first time, so the text shows at once; as it streams
    // in, off the main thread, showing the last parse meanwhile.
    // One parse at a time and none thrown away: a parse that outlasts the
    // next token finishes, then the newest text is parsed.
    val latest by rememberUpdatedState(text)
    val parsed = remember { Parsed(text, parts(text)) }
    var shown by remember { mutableStateOf(parsed.parts) }
    LaunchedEffect(parsed) {
        snapshotFlow { latest }.conflate().collect { next ->
            if (next != parsed.text) {
                parsed.text = next
                shown = withContext(Dispatchers.Default) { parts(next) }
            }
        }
    }
    val look = InlineLook(MaterialTheme.colorScheme.primary, Collie.colors.codeBackground)
    val blocks = @Composable {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            shown.forEachIndexed { index, part ->
                // A heading after text opens a new part: a little more room above it.
                val above = if (index > 0 && part.node is Heading) 6.dp else 0.dp
                key(index) { PartBlock(part, style, look, Modifier.padding(top = above)) }
            }
        }
    }
    if (selectable) SelectionContainer(modifier) { blocks() } else Box(modifier) { blocks() }
}

/** A part, skipped while it is the same as last time. */
@Composable
private fun PartBlock(
    part: Part,
    style: TextStyle,
    look: InlineLook,
    modifier: Modifier,
) = MarkdownBlock(part.node, style, look, modifier)

/** The text last parsed, and what it parsed to. */
private class Parsed(
    var text: String,
    val parts: List<Part>,
)

@Composable
private fun MarkdownBlock(
    node: Node,
    style: TextStyle,
    look: InlineLook,
    modifier: Modifier = Modifier,
) {
    val colors = MaterialTheme.colorScheme
    when (node) {
        is Paragraph -> Text(inline(node, look), modifier, style = style)
        is Heading ->
            Text(
                inline(node, look),
                modifier,
                style =
                    when (node.level) {
                        1 -> MaterialTheme.typography.titleLarge
                        2 -> MaterialTheme.typography.titleMedium
                        else -> MaterialTheme.typography.titleSmall
                    },
            )
        is FencedCodeBlock ->
            CodeBlock(node.literal.trimEnd('\n'), modifier, language = node.info.takeIf { it.isNotBlank() })
        is IndentedCodeBlock -> CodeBlock(node.literal.trimEnd('\n'), modifier)
        is HtmlBlock -> CodeBlock(node.literal.trimEnd('\n'), modifier)
        is BlockQuote -> {
            // The bar is drawn, not laid out: it spans whatever the quote holds.
            val bar = colors.outlineVariant
            Column(
                modifier
                    .drawBehind {
                        drawRoundRect(
                            bar,
                            size = Size(3.dp.toPx(), size.height),
                            cornerRadius = CornerRadius(1.5.dp.toPx()),
                        )
                    }.padding(start = 13.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                val quoted = style.copy(color = colors.onSurfaceVariant)
                for (child in node.children()) MarkdownBlock(child, quoted, look)
            }
        }
        is BulletList -> ListBlock(node, style, look, modifier) { "•" }
        is OrderedList -> ListBlock(node, style, look, modifier) { "${(node.markerStartNumber ?: 1) + it}." }
        is ThematicBreak -> HorizontalDivider(modifier)
        is TableBlock -> Table(node, style, look, modifier)
        else -> Text(inline(node, look), modifier, style = style)
    }
}

/**
 * Items hang beside their markers. The marker column is as wide as this list's widest marker,
 * numbers end-aligned so their dots line up; a task shows a box instead. Markers are not
 * selected with the text.
 */
@Composable
private fun ListBlock(
    list: CmListBlock,
    style: TextStyle,
    look: InlineLook,
    modifier: Modifier,
    marker: (Int) -> String,
) {
    val items = list.children().filterIsInstance<ListItem>().toList()
    val markers = items.indices.map(marker)
    val measurer = rememberTextMeasurer()
    val density = LocalDensity.current
    val tasks = items.any { it.firstChild is TaskListItemMarker }
    val (markerWidth, lineHeight) =
        remember(markers, style, tasks, density) {
            val widest = markers.maxOfOrNull { measurer.measure(it, style).size.width } ?: 0
            val line = measurer.measure("0", style).size.height
            with(density) {
                val width = widest.toDp()
                (if (tasks) maxOf(width, TASK_BOX) else width) to line.toDp()
            }
        }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(if (list.isTight) 4.dp else 8.dp)) {
        items.forEachIndexed { index, item ->
            val task = item.firstChild as? TaskListItemMarker
            Row {
                DisableSelection {
                    Box(Modifier.width(markerWidth).height(lineHeight), contentAlignment = Alignment.CenterEnd) {
                        if (task != null) {
                            TaskBox(task.isChecked)
                        } else {
                            Text(markers[index], style = style, textAlign = TextAlign.End)
                        }
                    }
                }
                Column(Modifier.padding(start = 6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    for (child in item.children()) {
                        if (child !is TaskListItemMarker) MarkdownBlock(child, style, look)
                    }
                }
            }
        }
    }
}

private val TASK_BOX = 15.dp

/** A task's box: an outline while open, filled and ticked once done. Drawn, so no glyph is copied. */
@Composable
private fun TaskBox(done: Boolean) {
    val colors = MaterialTheme.colorScheme
    val state = stringResource(if (done) R.string.task_done else R.string.task_open)
    Canvas(Modifier.size(TASK_BOX).semantics { stateDescription = state }) {
        val corner = CornerRadius(3.dp.toPx())
        if (done) {
            drawRoundRect(colors.primary, cornerRadius = corner)
            val tick =
                Path().apply {
                    moveTo(size.width * 0.27f, size.height * 0.52f)
                    lineTo(size.width * 0.43f, size.height * 0.68f)
                    lineTo(size.width * 0.74f, size.height * 0.36f)
                }
            drawPath(
                tick,
                colors.onPrimary,
                style = Stroke(1.75.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round),
            )
        } else {
            val stroke = 1.5.dp.toPx()
            drawRoundRect(
                colors.outline,
                topLeft = Offset(stroke / 2, stroke / 2),
                size = Size(size.width - stroke, size.height - stroke),
                cornerRadius = corner,
                style = Stroke(stroke),
            )
        }
    }
}

/** Code as written, scrolled sideways rather than wrapped, with a way to copy it. */
@Composable
fun CodeBlock(
    code: String,
    modifier: Modifier = Modifier,
    language: String? = null,
) {
    val colors = Collie.colors
    // Coloured once the highlighter has parsed it, off the main thread; while
    // it grows, the last colours stay on what they still fit.
    val highlighter = LocalCodeHighlighter.current
    val runs by produceState(emptyList<CodeRun>(), code, language, highlighter) {
        if (highlighter != null && language != null) {
            value = withContext(Dispatchers.Default) { highlighter.runs(code, CodeSource.Fence(language)) }
        }
    }
    val shown = remember(code, runs, colors.code) { highlighted(code, runs, colors.code) }
    val body: @Composable (Modifier) -> Unit = {
        Text(
            shown,
            style = CodeStyle,
            softWrap = false,
            modifier = it.horizontalScroll(rememberScrollState()),
        )
    }
    if (language == null) {
        // No name to head it: the copy button sits in the corner, over no empty bar.
        Box(
            modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(colors.codeBackground),
        ) {
            body(Modifier.padding(start = 10.dp, end = 40.dp, top = 10.dp, bottom = 10.dp))
            Box(Modifier.align(Alignment.TopEnd)) { DisableSelection { CopyButton(code, "code") } }
        }
        return
    }
    Column(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(colors.codeBackground),
    ) {
        // The header is the block's, not the code's: selecting the code leaves it out.
        DisableSelection {
            Row(
                Modifier
                    .fillMaxWidth()
                    .background(
                        MaterialTheme.colorScheme.onSurface.copy(alpha = 0.04f),
                    ).padding(start = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    language,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.weight(1f),
                )
                CopyButton(code, language)
            }
        }
        body(Modifier.padding(10.dp))
    }
}

/** Copies [code]; it turns into "copied" for a moment where the thumb is. */
@Composable
fun CopyButton(
    code: String,
    label: String,
) {
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    // Android shows what was copied too, but the button answers where the thumb is.
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(CollieMotion.DWELL_COPIED_MS)
            copied = false
        }
    }
    AnimatedContent(
        targetState = copied,
        transitionSpec = {
            (fadeIn(tween(CollieMotion.FADE_FAST_MS)) + scaleIn(CollieMotion.SnappyFloat, 0.8f)) togetherWith
                fadeOut(tween(CollieMotion.FADE_FAST_MS)) using SizeTransform(clip = false)
        },
        label = "copy",
    ) { done ->
        if (done) {
            Row(
                Modifier.height(36.dp).padding(horizontal = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    painterResource(R.drawable.ic_check),
                    null,
                    Modifier.size(14.dp),
                    tint = Collie.colors.live,
                )
                Text(
                    stringResource(R.string.copied),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(start = 4.dp),
                )
            }
        } else {
            IconButton(
                onClick = {
                    scope.launch {
                        clipboard.setClipEntry(ClipEntry(ClipData.newPlainText(label, code)))
                        copied = true
                    }
                },
                modifier = Modifier.size(36.dp),
            ) {
                Icon(
                    painterResource(R.drawable.ic_copy),
                    stringResource(R.string.copy),
                    Modifier.size(16.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

/**
 * Columns as wide as their content asks, within [CELL_MIN, CELL_MAX]; the table scrolls sideways
 * when wider than the screen. Cells keep the alignment the table gives them; a line under the
 * header and between rows.
 */
@Composable
private fun Table(
    table: TableBlock,
    style: TextStyle,
    look: InlineLook,
    modifier: Modifier,
) {
    val rows =
        table
            .children()
            .filter { it is TableHead || it is TableBody }
            .flatMap { it.children() }
            .filterIsInstance<TableRow>()
            .map { row -> row.children().filterIsInstance<TableCell>().toList() }
            .toList()
    val colors = MaterialTheme.colorScheme
    val heading = style.copy(fontWeight = FontWeight.SemiBold)
    Layout(
        content = {
            for (row in rows) {
                for (cell in row) {
                    Text(
                        inline(cell, look),
                        Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                        style = if (cell.isHeader) heading else style,
                        textAlign =
                            when (cell.alignment) {
                                TableCell.Alignment.CENTER -> TextAlign.Center
                                TableCell.Alignment.RIGHT -> TextAlign.End
                                else -> TextAlign.Start
                            },
                    )
                }
            }
            // A line under each row but the last; the header's is stronger.
            for (r in 0 until rows.size - 1) {
                val head = rows[r].firstOrNull()?.isHeader == true
                Box(Modifier.background(if (head) colors.outline else colors.outlineVariant))
            }
        },
        modifier =
            modifier
                .clip(RoundedCornerShape(6.dp))
                .background(colors.surfaceContainerLow)
                .horizontalScroll(rememberScrollState()),
    ) { measurables, _ ->
        val cells = rows.sumOf { it.size }
        var next = 0
        val asked =
            rows.map { row ->
                row.map { measurables[next++].maxIntrinsicWidth(Constraints.Infinity) }
            }
        val widths = columnWidths(asked, CELL_MIN.roundToPx(), CELL_MAX.roundToPx())
        next = 0
        val placed =
            rows.map { row ->
                row.indices.map { c ->
                    measurables[next++].measure(Constraints.fixedWidth(widths[c]))
                }
            }
        val heights = placed.map { row -> row.maxOfOrNull { it.height } ?: 0 }
        val width = widths.sum()
        val lines = measurables.drop(cells).map { it.measure(Constraints.fixed(width, 1)) }
        layout(width, heights.sum()) {
            var y = 0
            placed.forEachIndexed { r, row ->
                var x = 0
                row.forEachIndexed { c, cell ->
                    cell.place(x, y)
                    x += widths[c]
                }
                y += heights[r]
                lines.getOrNull(r)?.place(0, y - 1)
            }
        }
    }
}

private val CELL_MIN = 48.dp
private val CELL_MAX = 220.dp

private fun inline(
    node: Node,
    look: InlineLook,
): AnnotatedString =
    buildAnnotatedString {
        fun walk(n: Node) {
            when (n) {
                is MdText -> append(n.literal)
                is Code ->
                    withStyle(SpanStyle(fontFamily = JetBrainsMono, fontSize = 0.92.em, background = look.code)) {
                        append(n.literal)
                    }
                is Emphasis -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { n.children().forEach(::walk) }
                is StrongEmphasis ->
                    withStyle(
                        SpanStyle(fontWeight = FontWeight.SemiBold),
                    ) { n.children().forEach(::walk) }
                is Strikethrough ->
                    withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { n.children().forEach(::walk) }
                is Link -> linked(n.destination, look) { n.children().forEach(::walk) }
                // Images are never fetched: what the image is said to be stands in for it.
                is MdImage ->
                    linked(n.destination, look) {
                        if (n.firstChild != null) {
                            n.children().forEach(::walk)
                        } else {
                            append(n.title?.takeIf { it.isNotBlank() } ?: n.destination)
                        }
                    }
                is SoftLineBreak -> append(' ')
                is HardLineBreak -> append('\n')
                is HtmlInline -> append(n.literal)
                else -> n.children().forEach(::walk)
            }
        }
        node.children().forEach(::walk)
    }

/** [text] as a link to [destination] when the phone can open it; plain otherwise. */
private fun AnnotatedString.Builder.linked(
    destination: String,
    look: InlineLook,
    text: AnnotatedString.Builder.() -> Unit,
) {
    val target = linkTarget(destination)
    if (target == null) {
        text()
    } else {
        withLink(
            LinkAnnotation.Url(
                target,
                TextLinkStyles(SpanStyle(color = look.link, textDecoration = TextDecoration.Underline)),
            ),
        ) { text() }
    }
}
