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
        /** On a turn's last reply, once the turn is over: when it ended, and what it did. */
        val turn: TurnSummary? = null,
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

/** An ended turn, as its last reply's footer tells it. */
@Immutable
internal data class TurnSummary(
    /** When it ended, by the host's clock, in Unix milliseconds. */
    val at: Long,
    /** How long it ran, when that is known. */
    val elapsedMs: Long?,
    /** What its agent edited; `null` when nothing. */
    val edits: Edits?,
)

/** For each ended turn in [timeline] with a reply, its last reply's key and the turn's summary. */
internal fun turns(timeline: List<TimelineRow>): Map<String, TurnSummary> {
    val found = HashMap<String, TurnSummary>()
    var paths = HashSet<String>()
    var added = 0
    var removed = 0
    var reply: String? = null
    for (row in timeline) {
        when (val entry = row.entry) {
            is Entry.Message -> if (entry.role == Role.Agent) reply = row.key
            is Entry.ToolCall ->
                for (diff in entry.output.filterIsInstance<ToolOutput.Diff>()) {
                    // Each file is `op path`.
                    diff.files.mapTo(paths) { it.substringAfter(' ') }
                    diff.patch?.let(::patchSize)?.let { (plus, minus) ->
                        added += plus
                        removed += minus
                    }
                }
            is Entry.TurnEnd -> {
                val edits = if (paths.isEmpty()) null else Edits(paths.size, added, removed)
                reply?.let { found[it] = TurnSummary(entry.at, entry.elapsedMs, edits) }
                paths = HashSet()
                added = 0
                removed = 0
                reply = null
            }
            else -> {}
        }
    }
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
    val ended = turns(timeline)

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
            index in hidden || entry is Entry.TurnEnd -> {}
            entry is Entry.Decided -> {
                flush()
                shown += Shown.Settled(row.key, answers[index]?.let { timeline[it].entry as Entry.Asked }, entry)
            }
            else -> {
                flush()
                shown += Shown.Single(row, ended[row.key])
            }
        }
    }
    flush()
    return shown
}
