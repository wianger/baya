package dev.wianger.collie.feature.session

import androidx.compose.runtime.Immutable
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.TimelineRow

/** What the timeline shows: a row, a run of finished tool calls, or a settled question. */
@Immutable
internal sealed interface Shown {
    /** Stable while the thing it shows grows: a run keeps the key of its first call. */
    val key: String

    @Immutable
    data class Single(
        val row: TimelineRow,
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
                shown += Shown.Single(row)
            }
        }
    }
    flush()
    return shown
}
