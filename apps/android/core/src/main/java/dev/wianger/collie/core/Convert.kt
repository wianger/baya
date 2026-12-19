package dev.wianger.collie.core

import dev.wianger.collie.ffi.Answer
import dev.wianger.collie.ffi.ApprovalView
import dev.wianger.collie.ffi.BlockView
import dev.wianger.collie.ffi.ChangeKindView
import dev.wianger.collie.ffi.ChangesView
import dev.wianger.collie.ffi.CleanupPhaseView
import dev.wianger.collie.ffi.ClosedView
import dev.wianger.collie.ffi.ConfigCategoryView
import dev.wianger.collie.ffi.ConfigKindView
import dev.wianger.collie.ffi.ConfigView
import dev.wianger.collie.ffi.EntryView
import dev.wianger.collie.ffi.FileChangeView
import dev.wianger.collie.ffi.FileEntryView
import dev.wianger.collie.ffi.HostView
import dev.wianger.collie.ffi.IntegrationView
import dev.wianger.collie.ffi.LandedView
import dev.wianger.collie.ffi.LivenessView
import dev.wianger.collie.ffi.PhaseView
import dev.wianger.collie.ffi.QueuedPromptView
import dev.wianger.collie.ffi.RefusedView
import dev.wianger.collie.ffi.SessionRow
import dev.wianger.collie.ffi.ShellView
import dev.wianger.collie.ffi.StopView
import dev.wianger.collie.ffi.TermView
import dev.wianger.collie.ffi.ToolOutputView
import dev.wianger.collie.ffi.UnreachedView
import dev.wianger.collie.ffi.WorkspaceModeView
import dev.wianger.collie.ffi.Attachment as FfiAttachment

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
        desktop = desktop,
        problem = problem,
        versionMismatch = versionMismatch,
    )

internal fun UnreachedView.toUnreached() = Unreached(address, problem, versionMismatch)

internal fun SessionRow.toSummary() =
    SessionSummary(
        host = host,
        id = id,
        title = title,
        agent = agent,
        workspace = workspace,
        workspaceMode =
            when (workspaceMode) {
                WorkspaceModeView.DIRECT -> WorkspaceMode.Direct
                WorkspaceModeView.WORKTREE -> WorkspaceMode.Worktree
                WorkspaceModeView.SNAPSHOT -> WorkspaceMode.Snapshot
            },
        landsOn = landsOn,
        parent = parent,
        run = run?.let { RunRef(it.run, it.ordinal.toInt()) },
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
        belongs = belongs?.let { Belongs(it.session, it.companion, it.shell) },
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
                name,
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
        is EntryView.ToolCall ->
            Entry.ToolCall(
                title,
                kind,
                status,
                input,
                locations.map { Location(it.path, it.line?.toInt()) },
                output.map { it.toOutput(host) },
            )
        is EntryView.Plan -> Entry.Plan(items.map { PlanItem(it.content, it.status, it.priority) }, markdown)
        is EntryView.Terminal -> Entry.Command(id, command, cwd, output, truncated, exit)
        is EntryView.Compaction -> Entry.Compaction(status, summary.map { it.toBlock(host) }, error)
        is EntryView.Approval -> Entry.Asked(title, summary)
        is EntryView.Decided -> Entry.Decided(choice, kind?.let(::choiceKind), byDevice)
        is EntryView.Subagent -> Entry.Subagent(title, description, activity)
        is EntryView.Notice -> Entry.Notice(severity, title, description)
        is EntryView.Attachment -> Entry.Attachment(BlobRef(host, blob, size.toLong()), mime)
        is EntryView.TurnEnd -> Entry.TurnEnd(at.toLong(), elapsedMs?.toLong())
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

internal fun CleanupPhaseView.toPhase(): CleanupPhase =
    when (this) {
        CleanupPhaseView.IN_PROGRESS -> CleanupPhase.InProgress
        CleanupPhaseView.EXHAUSTED -> CleanupPhase.Exhausted
        CleanupPhaseView.SETTLED -> CleanupPhase.Settled
    }

/** How a delete ended, told apart from its answer: deleted, or refused as never done. */
internal fun Answer.toDeleteEnd(): DeleteEnd? =
    when (val outcome = toOutcome()) {
        is Outcome.Deleted -> DeleteEnd.Shells(outcome.failed, outcome.phase)
        is Outcome.Refused -> DeleteEnd.NotDeleted(outcome)
        else -> null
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
        is Answer.Importable ->
            Outcome.Importable(
                sessions.map { AgentSession(it.id, it.cwd, it.title, it.updated?.toLong(), it.imported) },
                complete,
            )
        Answer.Stale -> Outcome.Stale
        is Answer.Changes -> Outcome.ChangesPage(changes.toChanges())
        is Answer.Landed -> Outcome.Landed(landed.toLanding())
        is Answer.AtRisk ->
            Outcome.Discarding(
                AtRisk(
                    changed = risk.changed.toInt(),
                    paths = risk.paths,
                    unlanded = risk.unlanded.toInt(),
                    ignored = risk.ignored.toInt(),
                    ignoredPaths = risk.ignoredPaths,
                    kept = risk.kept,
                    token = risk.token,
                ),
            )
        is Answer.Discarded -> Outcome.Discarded(kept)
        is Answer.Deleted -> Outcome.Deleted(kept.map { it.toInt() }, failed, phase.toPhase())
        is Answer.Shell ->
            Outcome.Shell(
                when (val s = shell) {
                    is ShellView.Opened -> ShellResult.Opened(s.term.toInt(), s.created)
                    is ShellView.Choose -> ShellResult.Choose(s.terms.map { it.toInt() })
                    ShellView.Unknown -> ShellResult.Unknown
                    is ShellView.Failed -> ShellResult.Failed(s.why)
                },
            )
        is Answer.Run -> Outcome.RunKept(run.id)
        is Answer.RunSummary -> Outcome.Summary(summary.toSummary())
        is Answer.Files -> Outcome.Files(found.toFound())
        is Answer.Screen -> Outcome.Screen(port.toInt(), width.toInt(), height.toInt(), hold)
        is Answer.Refused -> Outcome.Refused(why.toWhy(), detail)
    }

private fun LandedView.toLanding() =
    Landing(
        commit = commit,
        branch = branch,
        into = into,
        integration =
            when (val i = integration) {
                IntegrationView.NotAsked -> Integration.NotAsked
                IntegrationView.Already -> Integration.Already
                IntegrationView.FastForward -> Integration.FastForward
                is IntegrationView.Merged -> Integration.Merged(i.merge)
                IntegrationView.NoBranch -> Integration.NoBranch
                is IntegrationView.CheckedOut -> Integration.CheckedOut(i.worktree)
                is IntegrationView.Conflicts -> Integration.Conflicts(i.paths)
                IntegrationView.Moved -> Integration.Moved
                IntegrationView.Altered -> Integration.Altered
            },
        closed = closed,
    )

internal fun ClosedView.toClosed(): Closed =
    when (this) {
        is ClosedView.Landed -> Closed.Landed(commit, into)
        is ClosedView.Discarded -> Closed.Discarded(kept)
    }

private fun ChangesView.toChanges() =
    Changes(
        base = base,
        at = at,
        totalFiles = totalFiles.toInt(),
        added = added.toLong(),
        removed = removed.toLong(),
        files = files.map { it.toFileChange() },
        more = more,
    )

private fun FileChangeView.toFileChange() =
    FileChange(
        path = path,
        from = from,
        kind =
            when (kind) {
                ChangeKindView.ADDED -> FileKind.Added
                ChangeKindView.MODIFIED -> FileKind.Modified
                ChangeKindView.DELETED -> FileKind.Deleted
                ChangeKindView.RENAMED -> FileKind.Renamed
                ChangeKindView.COPIED -> FileKind.Copied
                ChangeKindView.TYPE_CHANGED -> FileKind.TypeChanged
            },
        entry = entry.toFileEntry(),
        was = was?.toFileEntry(),
        added = added?.toLong(),
        removed = removed?.toLong(),
    )

private fun FileEntryView.toFileEntry() =
    when (this) {
        FileEntryView.FILE -> FileEntry.File
        FileEntryView.EXECUTABLE -> FileEntry.Executable
        FileEntryView.SYMLINK -> FileEntry.Symlink
        FileEntryView.SUBMODULE -> FileEntry.Submodule
    }

internal fun Attachment.toFfi() = FfiAttachment(blob, size.toULong(), mime, name)

private fun RefusedView.toWhy(): Why =
    when (this) {
        is RefusedView.NoSuchAgent -> Why.NoSuchAgent(agent)
        is RefusedView.NotADirectory -> Why.NotADirectory(path)
        is RefusedView.NoSuchRepository -> Why.NoSuchRepository(repo)
        is RefusedView.NoSuchHost -> Why.NoSuchHost(host)
        is RefusedView.UnreachableHost -> Why.UnreachableHost(host)
        RefusedView.NoSuchSession -> Why.NoSuchSession
        RefusedView.SessionNotLive -> Why.SessionNotLive
        RefusedView.SessionLive -> Why.SessionLive
        RefusedView.SessionStarting -> Why.SessionStarting
        RefusedView.HostStarting -> Why.HostStarting
        RefusedView.WorkerGone -> Why.WorkerGone
        RefusedView.WorkerSilent -> Why.WorkerSilent
        RefusedView.LaunchFailed -> Why.LaunchFailed
        RefusedView.NoSuchApproval -> Why.NoSuchApproval
        RefusedView.TurnNotRunning -> Why.TurnNotRunning
        RefusedView.Agent -> Why.Agent
        RefusedView.NoListing -> Why.NoListing
        RefusedView.LinkLost -> Why.LinkLost
        RefusedView.DirectPathOnly -> Why.DirectPathOnly
        RefusedView.NoScreen -> Why.NoScreen
        RefusedView.ScreenOff -> Why.ScreenOff
        RefusedView.ScreenBusy -> Why.ScreenBusy
        RefusedView.ScreenFailed -> Why.ScreenFailed
        RefusedView.BadPin -> Why.BadPin
        RefusedView.PairingFailed -> Why.PairingFailed
        RefusedView.SearchFailed -> Why.SearchFailed
        RefusedView.NotARepository -> Why.NotARepository
        RefusedView.NotAWorktree -> Why.NotAWorktree
        RefusedView.SessionClosed -> Why.SessionClosed
        RefusedView.SessionBusy -> Why.SessionBusy
        RefusedView.BadTitle -> Why.BadTitle
        RefusedView.SessionDeleted -> Why.SessionDeleted
        RefusedView.NoShellHere -> Why.NoShellHere
        RefusedView.ShellsOpen -> Why.ShellsOpen
        RefusedView.WorkspaceShared -> Why.WorkspaceShared
        RefusedView.SnapshotInUse -> Why.SnapshotInUse
        RefusedView.TreeFull -> Why.TreeFull
        RefusedView.WorkspaceChanged -> Why.WorkspaceChanged
        is RefusedView.NoSuchBase -> Why.NoSuchBase(base)
        RefusedView.NoSuchRun -> Why.NoSuchRun
        RefusedView.RunDiffers -> Why.RunDiffers
        RefusedView.RunSize -> Why.RunSize
        RefusedView.RunInUse -> Why.RunInUse
        RefusedView.NotServed -> Why.NotServed
        RefusedView.Other -> Why.Other
    }
