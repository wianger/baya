package dev.wianger.cockpit.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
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
    val document = remember(text) { parser.parse(text) as Document }
    SelectionContainer(modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (block in document.children()) MarkdownBlock(block, style)
        }
    }
}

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
            Row {
                Box(
                    Modifier
                        .width(3.dp)
                        .background(colors.outlineVariant)
                        .padding(vertical = 2.dp),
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

/** Code as written, scrolled sideways rather than wrapped. */
@Composable
fun CodeBlock(
    code: String,
    language: String? = null,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(Cockpit.colors.codeBackground)
            .padding(10.dp),
    ) {
        language?.let {
            Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Text(
            code,
            style = CodeStyle,
            softWrap = false,
            modifier = Modifier.horizontalScroll(rememberScrollState()),
        )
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
