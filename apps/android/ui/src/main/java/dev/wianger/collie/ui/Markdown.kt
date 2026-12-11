package dev.wianger.collie.ui

import android.content.ClipData
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.commonmark.ext.gfm.strikethrough.Strikethrough
import org.commonmark.ext.gfm.strikethrough.StrikethroughExtension
import org.commonmark.ext.gfm.tables.TableBlock
import org.commonmark.ext.gfm.tables.TableBody
import org.commonmark.ext.gfm.tables.TableCell
import org.commonmark.ext.gfm.tables.TableHead
import org.commonmark.ext.gfm.tables.TableRow
import org.commonmark.ext.gfm.tables.TablesExtension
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
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.StrongEmphasis
import org.commonmark.node.ThematicBreak
import org.commonmark.parser.Parser
import org.commonmark.node.Image as MdImage
import org.commonmark.node.Text as MdText

private val parser: Parser =
    Parser
        .builder()
        .extensions(listOf(TablesExtension.create(), StrikethroughExtension.create()))
        .build()

private fun Node.children(): Sequence<Node> = generateSequence(firstChild) { it.next }

/** Agent text as it was meant: CommonMark with GFM tables and strikethrough. Selectable. */
@Composable
fun Markdown(
    text: String,
    modifier: Modifier = Modifier,
    style: TextStyle = MaterialTheme.typography.bodyMedium,
) {
    // Parsed here the first time, so the text shows at once; as it streams
    // in, off the main thread, showing the last parse meanwhile.
    // One parse at a time and none thrown away: a parse that outlasts the
    // next token finishes, then the newest text is parsed.
    val latest by rememberUpdatedState(text)
    val parsed = remember { Parsed(text, parser.parse(text) as Document) }
    var document by remember { mutableStateOf(parsed.document) }
    LaunchedEffect(parsed) {
        snapshotFlow { latest }.conflate().collect { next ->
            if (next != parsed.text) {
                parsed.text = next
                document = withContext(Dispatchers.Default) { parser.parse(next) as Document }
            }
        }
    }
    SelectionContainer(modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (block in document.children()) MarkdownBlock(block, style)
        }
    }
}

/** The text last parsed, and what it parsed to. */
private class Parsed(
    var text: String,
    val document: Document,
)

@Composable
private fun MarkdownBlock(
    node: Node,
    style: TextStyle,
) {
    val colors = MaterialTheme.colorScheme
    when (node) {
        is Paragraph -> Text(inline(node, colors.primary), style = style)
        is Heading ->
            Text(
                inline(node, colors.primary),
                style =
                    when (node.level) {
                        1 -> MaterialTheme.typography.titleLarge
                        2 -> MaterialTheme.typography.titleMedium
                        else -> MaterialTheme.typography.titleSmall
                    },
            )
        is FencedCodeBlock -> CodeBlock(node.literal.trimEnd('\n'), node.info.takeIf { it.isNotBlank() })
        is IndentedCodeBlock -> CodeBlock(node.literal.trimEnd('\n'), null)
        is HtmlBlock -> CodeBlock(node.literal.trimEnd('\n'), null)
        is BlockQuote ->
            // As tall as what it quotes: the bar spans every line.
            Row(Modifier.height(IntrinsicSize.Min)) {
                Box(
                    Modifier
                        .width(3.dp)
                        .fillMaxHeight()
                        .clip(RoundedCornerShape(2.dp))
                        .background(colors.outlineVariant),
                )
                Column(Modifier.padding(start = 10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    for (child in node.children()) MarkdownBlock(child, style.copy(color = colors.onSurfaceVariant))
                }
            }
        is BulletList -> ListBlock(node, style) { "•" }
        is OrderedList -> ListBlock(node, style) { "${(node.markerStartNumber ?: 1) + it}." }
        is ThematicBreak -> HorizontalDivider()
        is TableBlock -> Table(node, style)
        else -> Text(inline(node, colors.primary), style = style)
    }
}

@Composable
private fun ListBlock(
    list: Node,
    style: TextStyle,
    marker: (Int) -> String,
) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        list.children().filterIsInstance<ListItem>().forEachIndexed { index, item ->
            Row {
                Text(marker(index), style = style, modifier = Modifier.width(22.dp))
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    for (child in item.children()) MarkdownBlock(child, style)
                }
            }
        }
    }
}

/** Code as written, scrolled sideways rather than wrapped, with a way to copy it. */
@Composable
fun CodeBlock(
    code: String,
    language: String? = null,
    modifier: Modifier = Modifier,
) {
    val colors = Collie.colors
    val body: @Composable (Modifier) -> Unit = {
        Text(
            code,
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
            Box(Modifier.align(Alignment.TopEnd)) { CopyButton(code, "code") }
        }
        return
    }
    Column(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(colors.codeBackground),
    ) {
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
        body(Modifier.padding(10.dp))
    }
}

/** Copies [code]; it turns into "copied" for a moment where the thumb is. */
@Composable
private fun CopyButton(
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

@Composable
private fun Table(
    table: TableBlock,
    style: TextStyle,
) {
    val rows =
        table.children().flatMap { section ->
            when (section) {
                is TableHead, is TableBody ->
                    section.children().filterIsInstance<TableRow>().map {
                        it to
                            (section is TableHead)
                    }
                else -> emptySequence()
            }
        }
    val primary = MaterialTheme.colorScheme.primary
    Column(
        Modifier
            .horizontalScroll(rememberScrollState())
            .clip(RoundedCornerShape(6.dp))
            .background(MaterialTheme.colorScheme.surfaceContainerLow),
    ) {
        for ((row, head) in rows) {
            Row {
                for (cell in row.children().filterIsInstance<TableCell>()) {
                    Text(
                        inline(cell, primary),
                        style = if (head) style.copy(fontWeight = FontWeight.SemiBold) else style,
                        modifier = Modifier.width(140.dp).padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
            }
        }
    }
}

private fun inline(
    node: Node,
    link: Color,
): AnnotatedString =
    buildAnnotatedString {
        fun walk(n: Node) {
            when (n) {
                is MdText -> append(n.literal)
                is Code ->
                    withStyle(SpanStyle(fontFamily = JetBrainsMono, background = Color(0x1F808080))) {
                        append(n.literal)
                    }
                is Emphasis -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { n.children().forEach(::walk) }
                is StrongEmphasis ->
                    withStyle(
                        SpanStyle(fontWeight = FontWeight.SemiBold),
                    ) { n.children().forEach(::walk) }
                is Strikethrough ->
                    withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { n.children().forEach(::walk) }
                is Link ->
                    withLink(
                        LinkAnnotation.Url(
                            n.destination,
                            TextLinkStyles(SpanStyle(color = link, textDecoration = TextDecoration.Underline)),
                        ),
                    ) { n.children().forEach(::walk) }
                is MdImage -> append(n.title ?: n.destination)
                is SoftLineBreak -> append(' ')
                is HardLineBreak -> append('\n')
                is HtmlInline -> append(n.literal)
                else -> n.children().forEach(::walk)
            }
        }
        node.children().forEach(::walk)
    }
