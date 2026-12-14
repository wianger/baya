package dev.wianger.collie.feature.session

import dev.wianger.collie.ui.CodeRun

/** A text's lines, without their ends (`\n`, or `\r\n`); a final line end starts no line of its own. */
internal class Lines(
    val text: String,
) {
    private val starts: IntArray

    init {
        val found = ArrayList<Int>()
        found += 0
        for (i in text.indices) if (text[i] == '\n' && i + 1 < text.length) found += i + 1
        starts = found.toIntArray()
    }

    val count: Int get() = starts.size

    fun start(line: Int): Int = starts[line]

    /** Where [line] ends, its line end left out. */
    fun end(line: Int): Int {
        var end = if (line + 1 < count) starts[line + 1] - 1 else text.length
        // The last line may end with the text's final line end.
        if (line + 1 == count && end > starts[line] && text[end - 1] == '\n') end--
        if (end > starts[line] && text[end - 1] == '\r') end--
        return end
    }

    operator fun get(line: Int): String = text.substring(start(line), end(line))
}

/** [runs] of the whole text, cut to each line and counted from its start. */
internal fun runsByLine(
    lines: Lines,
    runs: List<CodeRun>,
): Array<List<CodeRun>> {
    val out = Array(lines.count) { mutableListOf<CodeRun>() }
    var line = 0
    for (run in runs.sortedBy { it.start }) {
        while (line + 1 < lines.count && lines.start(line + 1) <= run.start) line++
        var at = line
        while (at < lines.count && lines.start(at) < run.end) {
            val start = maxOf(run.start, lines.start(at)) - lines.start(at)
            val end = minOf(run.end, lines.end(at)) - lines.start(at)
            if (start < end) out[at] += CodeRun(start, end, run.kind)
            at++
        }
    }
    return Array(lines.count) { out[it] }
}

/** Where [query] is found, ignoring case. */
internal data class Found(
    val line: Int,
    val start: Int,
    val end: Int,
)

/** The most matches a search counts. */
internal const val MOST_FOUND = 10_000

/** Each place [query] is in [lines], in order; at most [MOST_FOUND]. */
internal fun find(
    lines: Lines,
    query: String,
): List<Found> {
    if (query.isEmpty()) return emptyList()
    val out = ArrayList<Found>()
    for (line in 0 until lines.count) {
        val text = lines[line]
        var from = 0
        while (true) {
            val at = text.indexOf(query, from, ignoreCase = true)
            if (at < 0) break
            out += Found(line, at, at + query.length)
            if (out.size == MOST_FOUND) return out
            from = at + maxOf(1, query.length)
        }
    }
    return out
}

/** The cells [text] takes in a monospace font: wide characters two, a tab four. */
internal fun cells(text: String): Int {
    var cells = 0
    var i = 0
    while (i < text.length) {
        val c = text.codePointAt(i)
        cells +=
            when {
                c == '\t'.code -> 4
                wide(c) -> 2
                else -> 1
            }
        i += Character.charCount(c)
    }
    return cells
}

/** The widest of [lines] in cells. */
internal fun widest(lines: Lines): Int = (0 until lines.count).maxOfOrNull { cells(lines[it]) } ?: 0

/** East Asian wide and full-width characters, and emoji. */
private fun wide(c: Int) =
    c in 0x1100..0x115F ||
        c in 0x2E80..0xA4CF ||
        c in 0xAC00..0xD7A3 ||
        c in 0xF900..0xFAFF ||
        c in 0xFE30..0xFE4F ||
        c in 0xFF00..0xFF60 ||
        c in 0xFFE0..0xFFE6 ||
        c in 0x1F300..0x1FAFF ||
        c in 0x20000..0x3FFFD

/** Characters a line is cut into for drawing it unwrapped: only the pieces in view are laid out. */
internal const val CHUNK = 256

/**
 * A line cut into pieces of about [CHUNK] characters (never inside a character), with the cell
 * each piece starts at: a line of any length is drawn by the few pieces in view.
 */
internal class Slices(
    text: String,
) {
    /** Where each piece starts, then the line's end. */
    val chars: IntArray

    /** The cell each piece starts at, then the line's width in cells. */
    val cells: IntArray

    init {
        val starts = ArrayList<Int>()
        var at = 0
        while (at < text.length) {
            starts += at
            var end = minOf(at + CHUNK, text.length)
            if (end < text.length && Character.isLowSurrogate(text[end])) end += 1
            at = end
        }
        if (starts.isEmpty()) starts += 0
        chars = IntArray(starts.size + 1) { if (it < starts.size) starts[it] else text.length }
        cells = IntArray(chars.size)
        for (i in 1 until chars.size) cells[i] = cells[i - 1] + cells(text.substring(chars[i - 1], chars[i]))
    }

    /** How many pieces. */
    val count: Int get() = chars.size - 1

    /** The piece holding cell [cell]: the last when past the end. */
    fun at(cell: Float): Int {
        var lo = 0
        var hi = count - 1
        while (lo < hi) {
            val mid = (lo + hi + 1) / 2
            if (cells[mid] <= cell) lo = mid else hi = mid - 1
        }
        return lo
    }
}
