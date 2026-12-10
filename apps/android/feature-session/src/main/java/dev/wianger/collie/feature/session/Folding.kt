package dev.wianger.collie.feature.session

import androidx.compose.runtime.Immutable
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.TimelineRow

/** What the timeline shows: a row, a run of finished tool calls, or a settled question. */
@Immutable
internal sealed interface Shown {
    /** Stable while the thing it shows grows: a run keeps the key of its first call. */
    val key: String

    data class Single(
        val row: TimelineRow,
    ) : Shown {
        override val key get() = row.key
    }

    /** Tool calls that finished one after another, shown as one line until opened. */
    data class Run(
        override val key: String,
        val calls: List<Entry.ToolCall>,
    ) : Shown

    /** A question and how it was settled, as one line. */
    data class Settled(
        override val key: String,
        val asked: Entry.Asked?,
        val decided: Entry.Decided,
    ) : Shown
}

/** Whether a tool call is over: its run can fold it away. */
internal val Entry.ToolCall.finished get() = status == "completed" || status == "failed"

/**
 * Folds [timeline] for showing. A question still open is left out while
 * [asking]: the approval itself stands at the composer.
 */
internal fun fold(
    timeline: List<TimelineRow>,
    asking: Boolean,
): List<Shown> {
    // A decision answers the latest question before it still open.
    val answers = HashMap<Int, Int>()
    val open = ArrayDeque<Int>()
    timeline.forEachIndexed { index, row ->
        when (row.entry) {
            is Entry.Asked -> open.addLast(index)
            is Entry.Decided -> open.removeLastOrNull()?.let { answers[index] = it }
            else -> {}
        }
    }
    val answered = answers.values.toSet()

    val shown = ArrayList<Shown>()
    var run: Pair<String, MutableList<Entry.ToolCall>>? = null

    fun flush() {
        run?.let { (key, calls) -> shown += Shown.Run(key, calls) }
        run = null
    }
    timeline.forEachIndexed { index, row ->
        val entry = row.entry
        when {
            entry is Entry.ToolCall && entry.finished -> {
                val current = run ?: ("run:${row.key}" to mutableListOf<Entry.ToolCall>()).also { run = it }
                current.second += entry
            }
            entry is Entry.Asked && (index in answered || asking) -> {}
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
