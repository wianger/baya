package dev.wianger.cockpit.core

import dev.wianger.cockpit.ffi.Answer
import dev.wianger.cockpit.ffi.ApprovalView
import dev.wianger.cockpit.ffi.BlockView
import dev.wianger.cockpit.ffi.ConfigCategoryView
import dev.wianger.cockpit.ffi.ConfigKindView
import dev.wianger.cockpit.ffi.ConfigView
import dev.wianger.cockpit.ffi.EntryView
import dev.wianger.cockpit.ffi.HostView
import dev.wianger.cockpit.ffi.LivenessView
import dev.wianger.cockpit.ffi.PhaseView
import dev.wianger.cockpit.ffi.PushView
import dev.wianger.cockpit.ffi.QueuedPromptView
import dev.wianger.cockpit.ffi.SessionRow
import dev.wianger.cockpit.ffi.StopView
import dev.wianger.cockpit.ffi.TermView
import dev.wianger.cockpit.ffi.ToolOutputView
import dev.wianger.cockpit.ffi.UnreachedView
import dev.wianger.cockpit.ffi.Attachment as FfiAttachment

// The FFI's records into the app's types. Only :core sees the former.

internal fun HostView.toHost() =
    Host(
        id = id,
        label = label,
        address = address,
        linked = linked,
        path =
            when (direct) {
                null -> null
                true -> Path.Direct
                false -> Path.Relayed(relayRegion.orEmpty())
            },
        rttMs = rttMs?.toInt(),
        agents = agents,
        repos = repos,
        push =
            when (val push = push) {
                PushView.Unknown -> Push.None
                PushView.Registered -> Push.Registered
                is PushView.Refused -> Push.Refused(push.reason)
            },
    )

internal fun UnreachedView.toUnreached() = Unreached(address, problem, versionMismatch)

internal fun SessionRow.toSummary() =
    SessionSummary(
        host = host,
        id = id,
        title = title,
        agent = agent,
        workspace = workspace,
        workspaceMode = workspaceMode,
        parent = parent,
        liveness =
            when (liveness) {
                LivenessView.LIVE -> Liveness.Live
                LivenessView.UNRESPONSIVE -> Liveness.Unresponsive
                LivenessView.DEAD -> Liveness.Dead
            },
        runningTurn = running?.toInt(),
        endedTurn = ended?.toInt(),
        queued = queued.toInt(),
        approvals = approvals.toInt(),
        updatedAtMs = updatedAtMs.toLong(),
    )

internal fun ApprovalView.toApproval() =
    Approval(
        host = host,
        session = session,
        requestId = requestId,
        fenceEpoch = fenceEpoch.toInt(),
        title = title,
        summary = summary,
        command = command,
        cwd = cwd,
        choices =
            options.map {
                Choice(
                    it.id,
                    it.label,
                    choiceKind(it.kind),
                )
            },
        expiresAtMs = expiresAtMs.toLong(),
    )

internal fun TermView.toTerminal() =
    Terminal(
        id = id.toInt(),
        name = name,
        title = title,
        argv = argv,
        cwd = cwd,
        cols = cols.toInt(),
        rows = rows.toInt(),
        status = status,
        ended = ended,
    )

internal fun BlockView.toBlock(host: String): Block =
    when (this) {
        is BlockView.Text -> Block.Text(text)
        is BlockView.Thinking -> Block.Thinking(text)
        is BlockView.Image -> Block.Image(BlobRef(host, blob, size.toLong()), mime, width?.toInt(), height?.toInt())
        is BlockView.Audio -> Block.Audio(BlobRef(host, blob, size.toLong()), mime)
        is BlockView.Link -> Block.Link(uri, name)
        is BlockView.Resource ->
            Block.Resource(
                uri,
                mime,
                text,
                blob?.let { b -> size?.let { BlobRef(host, b, it.toLong()) } },
            )
        is BlockView.Skill -> Block.Skill(name)
    }

private fun ToolOutputView.toOutput(host: String): ToolOutput =
    when (this) {
        is ToolOutputView.Content -> ToolOutput.Content(block.toBlock(host))
        is ToolOutputView.Diff -> ToolOutput.Diff(files, patch)
        is ToolOutputView.Terminal -> ToolOutput.Terminal(id)
        is ToolOutputView.Session -> ToolOutput.Session(id)
    }

internal fun EntryView.toEntry(host: String): Entry =
    when (this) {
        is EntryView.Message ->
            Entry.Message(
                when (role) {
                    "user" -> Role.User
                    "agent" -> Role.Agent
                    else -> Role.Session
                },
                from,
                blocks.map { it.toBlock(host) },
            )
        is EntryView.ToolCall -> Entry.ToolCall(title, kind, status, input, locations, output.map { it.toOutput(host) })
        is EntryView.Plan -> Entry.Plan(items.map { PlanItem(it.content, it.status, it.priority) }, markdown)
        is EntryView.Terminal -> Entry.Command(id, command, cwd, output, truncated, exit)
        is EntryView.Compaction -> Entry.Compaction(status, summary.map { it.toBlock(host) }, error)
        is EntryView.Approval -> Entry.Asked(title, summary)
        is EntryView.Decided -> Entry.Decided(choice, kind?.let(::choiceKind), byDevice)
        is EntryView.Subagent -> Entry.Subagent(title, description, activity)
        is EntryView.Notice -> Entry.Notice(severity, title, description)
        is EntryView.Attachment -> Entry.Attachment(BlobRef(host, blob, size.toLong()), mime)
    }

internal fun ConfigView.toConfig(): ConfigOption =
    ConfigOption(
        id = id,
        name = name,
        description = description,
        category =
            when (category) {
                null -> null
                ConfigCategoryView.Mode -> ConfigCategory.Mode
                ConfigCategoryView.Model -> ConfigCategory.Model
                ConfigCategoryView.ModelConfig -> ConfigCategory.ModelConfig
                ConfigCategoryView.Speed -> ConfigCategory.Speed
                ConfigCategoryView.ThoughtLevel -> ConfigCategory.ThoughtLevel
                is ConfigCategoryView.Other -> ConfigCategory.Other
            },
        kind =
            when (val k = kind) {
                is ConfigKindView.Select ->
                    ConfigKind.Select(
                        k.current,
                        k.choices.map { ConfigChoice(it.value, it.name, it.description, it.group) },
                    )
                is ConfigKindView.Switch -> ConfigKind.Switch(k.on)
            },
    )

private fun choiceKind(kind: String): ChoiceKind =
    when (kind) {
        "allow_once" -> ChoiceKind.AllowOnce
        "allow_always" -> ChoiceKind.AllowAlways
        "reject_once" -> ChoiceKind.RejectOnce
        "reject_always" -> ChoiceKind.RejectAlways
        else -> ChoiceKind.Other
    }

internal fun StopView.toStop(): Stop =
    when (this) {
        StopView.EndTurn -> Stop.EndTurn
        StopView.MaxTokens -> Stop.MaxTokens
        StopView.MaxTurnRequests -> Stop.MaxTurnRequests
        StopView.Refusal -> Stop.Refusal
        StopView.Cancelled -> Stop.Cancelled
        is StopView.Error -> Stop.Error(why)
        is StopView.Other -> Stop.Other(reason)
    }

internal fun PhaseView.toPhase(): Phase =
    when (this) {
        PhaseView.Loading -> Phase.Loading
        PhaseView.Syncing -> Phase.Syncing
        PhaseView.Live -> Phase.Live
        PhaseView.Settled -> Phase.Settled
        PhaseView.Offline -> Phase.Offline
        PhaseView.Gone -> Phase.Gone
        is PhaseView.Failed -> Phase.Failed(why)
    }

internal fun QueuedPromptView.toQueued(host: String) = QueuedPrompt(id, turn.toInt(), blocks.map { it.toBlock(host) })

internal fun Answer.toOutcome(): Outcome =
    when (this) {
        Answer.Done -> Outcome.Done
        is Answer.Created -> Outcome.Created(session)
        is Answer.Turn -> Outcome.Turn(turn.toInt(), queued)
        is Answer.Hits -> Outcome.Hits(hits.map { SearchHit(it.session, it.message, it.snippet) })
        Answer.Stale -> Outcome.Stale
        is Answer.Refused -> Outcome.Refused(reason)
    }

internal fun Attachment.toFfi() = FfiAttachment(blob, size.toULong(), mime, name)
