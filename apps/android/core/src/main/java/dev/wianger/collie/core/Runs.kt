package dev.wianger.collie.core

import dev.wianger.collie.ffi.ComparedView
import dev.wianger.collie.ffi.DiffView
import dev.wianger.collie.ffi.RunSummaryView
import dev.wianger.collie.ffi.RunView
import dev.wianger.collie.ffi.StageView
import dev.wianger.collie.ffi.maxRunMembers
import java.util.UUID

/** A session's place in a parallel run: its [ordinal], from 0, in the order the agents were asked for. */
data class RunRef(
    val run: String,
    val ordinal: Int,
)

/** One prompt given to several agents, each in a worktree of one repository from one commit. */
data class Run(
    val host: String,
    val id: String,
    val createdAtMs: Long,
    /** The repository as it was named. */
    val repo: String,
    /** The commit every member starts from. */
    val base: String,
    /** The branch the members land on; none for a commit. */
    val branch: String?,
    val prompt: String,
    /** Asked to stop: members not yet started never are. */
    val cancelled: Boolean,
    val members: List<RunMember>,
) {
    /** Nothing more happens to any member as part of the run. */
    val settled: Boolean get() = members.all { it.stage.settled }
}

data class RunMember(
    val ordinal: Int,
    val agent: String,
    val mode: String?,
    /** Its session, whether or not it began. */
    val session: String,
    val stage: Stage,
)

/** How far a member got. */
sealed interface Stage {
    val settled: Boolean get() = this !is Waiting && this !is Started

    data object Waiting : Stage

    /** Its session exists; its prompt is on its way. */
    data object Started : Stage

    data object Prompted : Stage

    /** Stopped short; [started]: its session exists. */
    data class Failed(
        val why: String,
        val started: Boolean,
    ) : Stage

    data object Cancelled : Stage
}

/** One of a host's agents, and how many members run it. */
data class RunAgent(
    val agent: String,
    val count: Int,
    val mode: String? = null,
)

/** A run's members compared, by ordinal; a member without a session has none. */
data class RunSummary(
    val run: String,
    val members: Map<Int, Compared>,
)

/** What a member's session came to so far. */
data class Compared(
    /** How its last ended turn stopped. */
    val stop: Stop?,
    /** The start of its final reply, and whether more follows. */
    val reply: String?,
    val replyCut: Boolean,
    val closed: Closed?,
    val changes: RunDiff,
)

sealed interface RunDiff {
    data class Totals(
        val files: Int,
        val added: Long,
        val removed: Long,
    ) : RunDiff

    data object Discarded : RunDiff

    data class Unreadable(
        val why: String,
    ) : RunDiff
}

/** Most members a run has. */
fun mostRunMembers(): Int = maxRunMembers().toInt()

/** A new run's own ID: the same one asks again safely. */
fun newRunId(): String = UUID.randomUUID().toString().replace("-", "")

internal fun RunView.toRun(host: String) =
    Run(
        host = host,
        id = id,
        createdAtMs = createdAtMs.toLong(),
        repo = repo,
        base = base,
        branch = branch,
        prompt = prompt,
        cancelled = cancelled,
        members =
            members.map {
                RunMember(
                    ordinal = it.ordinal.toInt(),
                    agent = it.agent,
                    mode = it.mode,
                    session = it.session,
                    stage =
                        when (val stage = it.stage) {
                            StageView.Waiting -> Stage.Waiting
                            StageView.Started -> Stage.Started
                            StageView.Prompted -> Stage.Prompted
                            is StageView.Failed -> Stage.Failed(stage.why, stage.started)
                            StageView.Cancelled -> Stage.Cancelled
                        },
                )
            },
    )

internal fun RunSummaryView.toSummary() =
    RunSummary(
        run = run,
        members =
            members
                .mapNotNull { member -> member.compared?.let { member.ordinal.toInt() to it.toCompared() } }
                .toMap(),
    )

private fun ComparedView.toCompared() =
    Compared(
        stop = stop?.toStop(),
        reply = reply,
        replyCut = replyCut,
        closed = closed?.toClosed(),
        changes =
            when (val diff = changes) {
                is DiffView.Totals -> RunDiff.Totals(diff.files.toInt(), diff.added.toLong(), diff.removed.toLong())
                DiffView.Discarded -> RunDiff.Discarded
                is DiffView.Unreadable -> RunDiff.Unreadable(diff.why)
            },
    )
