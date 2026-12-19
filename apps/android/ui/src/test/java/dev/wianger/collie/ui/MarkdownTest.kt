package dev.wianger.collie.ui

import org.commonmark.ext.task.list.items.TaskListItemMarker
import org.commonmark.node.BulletList
import org.commonmark.node.Link
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.Paragraph
import org.commonmark.node.Text
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MarkdownTest {
    /** Every case the desktop is checked against shows what it must. */
    @Test
    fun windowsPathsShowAsWritten() {
        val cases = java.io.File(System.getProperty("collie.markdownPaths")!!).readLines()
        for (case in cases.filter { it.isNotEmpty() && !it.startsWith('#') }) {
            val (source, shows) = case.split('\t', limit = 2)
            val shown = StringBuilder()
            parseMarkdown(source.replace('⏎', '\n')).accept(
                object : org.commonmark.node.AbstractVisitor() {
                    override fun visit(text: Text) {
                        shown.append(text.literal)
                    }

                    override fun visit(code: org.commonmark.node.Code) {
                        shown.append(code.literal)
                    }

                    override fun visit(block: org.commonmark.node.FencedCodeBlock) {
                        shown.append(block.literal)
                    }
                },
            )
            assertTrue("$source shows $shown, not $shows", shown.contains(shows))
        }
    }

    private fun Node.children(): List<Node> = generateSequence(firstChild) { it.next }.toList()

    @Test
    fun aTaskItemStartsWithItsMarkerAndKeepsItsText() {
        val list = parseMarkdown("- [ ] open\n- [x] done\n- plain").firstChild as BulletList
        val items = list.children().map { it as ListItem }
        val markers = items.map { it.firstChild as? TaskListItemMarker }
        assertEquals(listOf(false, true, null), markers.map { it?.isChecked })
        val text = (items[0].children()[1] as Paragraph).firstChild as Text
        assertEquals("open", text.literal)
    }

    @Test
    fun aBareUrlIsALink() {
        val paragraph = parseMarkdown("see https://example.com/a and www.example.org").firstChild
        val links = paragraph.children().filterIsInstance<Link>().map { it.destination }
        assertEquals(listOf("https://example.com/a", "http://www.example.org"), links)
    }

    @Test
    fun onlyTheWebAndMailOpen() {
        assertEquals("https://a.b/c", linkTarget("https://a.b/c"))
        assertEquals("HTTP://a.b", linkTarget("HTTP://a.b"))
        assertEquals("mailto:x@y.z", linkTarget("mailto:x@y.z"))
        assertNull(linkTarget("src/main.rs"))
        assertNull(linkTarget("file:///home/x/a.rs"))
        assertNull(linkTarget("javascript:alert(1)"))
        assertNull(linkTarget("#heading"))
    }

    @Test
    fun columnsAreAsWideAsTheirWidestCellWithinBounds() {
        val widths = columnWidths(listOf(listOf(10, 100, 500), listOf(60, 20), listOf(5)), min = 48, max = 220)
        assertArrayEquals(intArrayOf(60, 100, 220), widths)
        assertArrayEquals(intArrayOf(), columnWidths(emptyList(), 48, 220))
    }

    @Test
    fun runsColourTheirRangesAndOlderOnesPastTheEndAreDropped() {
        val code = "val x"
        val text =
            highlighted(code, listOf(CodeRun(0, 3, CodeKind.Keyword), CodeRun(4, 9, CodeKind.String)), LightCode)
        assertEquals(code, text.text)
        assertEquals(listOf(0 to 3), text.spanStyles.map { it.start to it.end })
        assertEquals(
            LightCode.keyword,
            text.spanStyles
                .single()
                .item.color,
        )
    }

    @Test
    fun asTextGrowsOnlyTheGrowingBlockChanges() {
        val before = parts("# Title\n\nFirst paragraph.\n\nSecond is gro")
        val after = parts("# Title\n\nFirst paragraph.\n\nSecond is growing")
        assertEquals(3, after.size)
        assertEquals(before[0], after[0])
        assertEquals(before[1], after[1])
        assertNotEquals(before[2], after[2])
    }

    @Test
    fun aLinkDefinitionChangesEveryBlockAndShowsNothing() {
        val before = parts("See [the docs][d].\n\nMore.")
        val after = parts("See [the docs][d].\n\nMore.\n\n[d]: https://example.com")
        // The definition turns the first block's text into a link, though its source is the same.
        assertNotEquals(before[0], after[0])
        assertEquals(2, after.size)
    }

    /**
     * Windows paths in prose are escaped before parsing, which makes the
     * text parsed longer than the text given: every prefix of a message
     * with paths, as it streams in, splits into its blocks, each its own.
     */
    @Test
    fun textWithWindowsPathsSplitsIntoBlocksAtEveryLength() {
        val messages =
            listOf(
                "Installed under C:\\Users\\x\\.pi\\agent_bin and \\\\host\\share\\a-b.c.\n\nThen:\n\n- C:\\tmp\\one_two.txt",
                "# Paths\n\nC:\\a\\b.c D:\\e\\f_g (h) [i]\n\n```\nC:\\code\\kept\n```\n\nlast C:\\x\\y.z",
            )
        for (message in messages) {
            for (end in 0..message.length) {
                val text = message.substring(0, end)
                val shown = parts(text)
                assertEquals(
                    text,
                    parseMarkdown(text).children().count {
                        it !is org.commonmark.node.LinkReferenceDefinition
                    },
                    shown.size,
                )
            }
        }
        // Blocks before a path that grows stay the same.
        val before = parts("First C:\\a\\b.c\n\nSecond C:\\d")
        val after = parts("First C:\\a\\b.c\n\nSecond C:\\d\\e_f.g")
        assertEquals(before[0], after[0])
        assertNotEquals(before[1], after[1])
    }
}
