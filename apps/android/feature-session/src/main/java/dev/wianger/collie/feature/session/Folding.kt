package dev.wianger.collie.feature.session

import androidx.compose.runtime.Immutable
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.Role
import dev.wianger.collie.core.TimelineRow
import dev.wianger.collie.core.ToolOutput

/** What the timeline shows: a row, a run of finished tool calls, or a settled question. */
@Immutable
internal sealed interface Shown {
    /** Stable while the thing it shows grows: a run keeps the key of its first call. */
    val key: String

    @Immutable
    data class Single(
        val row: TimelineRow,
        /** On a turn's last reply, once the turn is over: what its agent edited. */
        val edits: Edits? = null,
    ) : Shown {
        override val key get() = row.key
    }

    /** Tool calls that finished one after another, shown as one line until opened. */
    @Immutable
    data class Run(
        override val key: String,
        val rows: List<TimelineRow>,
    ) : Shown {
        val calls get() = rows.map { it.entry as Entry.ToolCall }
    }

    /** A question and how it was settled, as one line. */
    @Immutable
    data class Settled(
        override val key: String,
        val asked: Entry.Asked?,
        val decided: Entry.Decided,
    ) : Shown
}

/**
 * The files a turn's agent edited, as its edit tools reported them, and
 * the lines their patches add and remove. Changes made any other way, by
 * a shell command say, are not in it.
 */
@Immutable
internal data class Edits(
    val files: Int,
    val added: Int,
    val removed: Int,
)

/** For each turn over in [timeline], its last reply's key and what the turn edited, if anything. */
internal fun edits(
    timeline: List<TimelineRow>,
    running: Boolean,
): Map<String, Edits> {
    val found = HashMap<String, Edits>()
    var paths = HashSet<String>()
    var added = 0
    var removed = 0
    var reply: String? = null

    fun close() {
        val key = reply
        if (key != null && paths.isNotEmpty()) found[key] = Edits(paths.size, added, removed)
        paths = HashSet()
        added = 0
        removed = 0
        reply = null
    }
    for (row in timeline) {
        when (val entry = row.entry) {
            is Entry.Message ->
                when (entry.role) {
                    Role.User -> close()
                    Role.Agent -> reply = row.key
                    Role.Session -> {}
                }
            is Entry.ToolCall ->
                for (diff in entry.output.filterIsInstance<ToolOutput.Diff>()) {
                    // Each file is `op path`.
                    diff.files.mapTo(paths) { it.substringAfter(' ') }
                    diff.patch?.let(::patchSize)?.let { (plus, minus) ->
                        added += plus
                        removed += minus
                    }
                }
            else -> {}
        }
    }
    // The turn still running may say more yet.
    if (!running) close()
    return found
}

/** Whether a tool call is over, however it ended: its run can fold it away. */
internal val Entry.ToolCall.finished get() = status != "pending" && status != "in_progress"

/**
 * Folds [timeline] for showing. The [asking] questions still open, the
 * latest ones, are left out: the approvals themselves stand at the
 * composer. While a turn is [running], the call that finished last stays
 * open until something follows it, so the user sees how it ended.
 */
internal fun fold(
    timeline: List<TimelineRow>,
    asking: Int,
    running: Boolean = false,
): List<Shown> {
    // Questions are answered in the order they were asked.
    val answers = HashMap<Int, Int>()
    val open = ArrayDeque<Int>()
    timeline.forEachIndexed { index, row ->
        when (row.entry) {
            is Entry.Asked -> open.addLast(index)
            is Entry.Decided -> open.removeFirstOrNull()?.let { answers[index] = it }
            else -> {}
        }
    }
    val hidden = answers.values.toSet() + open.takeLast(asking)
    val last = timeline.lastIndex
    val edited = edits(timeline, running)

    val shown = ArrayList<Shown>()
    var run: MutableList<TimelineRow>? = null

    fun flush() {
        run?.let { shown += Shown.Run("run:${it.first().key}", it) }
        run = null
    }
    timeline.forEachIndexed { index, row ->
        val entry = row.entry
        when {
            entry is Entry.ToolCall && entry.finished && !(running && index == last) ->
                (run ?: mutableListOf<TimelineRow>().also { run = it }) += row
            index in hidden -> {}
            entry is Entry.Decided -> {
                flush()
                shown += Shown.Settled(row.key, answers[index]?.let { timeline[it].entry as Entry.Asked }, entry)
            }
            else -> {
                flush()
                shown += Shown.Single(row, edited[row.key])
            }
        }
    }
    flush()
    return shown
}
