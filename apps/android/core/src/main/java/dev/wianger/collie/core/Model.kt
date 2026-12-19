package dev.wianger.collie.core

/** A host of the Tailnet as the phone sees it. */
data class Host(
    val id: String,
    val label: String,
    val address: String,
    val linked: Boolean,
    /** `null` until the host says; a DERP region when relayed. */
    val path: Path?,
    val rttMs: Int?,
    val agents: List<String>,
    val repos: List<String>,
    /** It shows its desktop to the phone. */
    val desktop: Boolean,
    /** Why it was last not reached, while it is not linked. */
    val problem: String? = null,
    /** It speaks another protocol: one side needs updating. */
    val versionMismatch: Boolean = false,
)

/** An address the user added that has not linked yet. */
data class Unreached(
    val address: String,
    val problem: String?,
    /** The host speaks another protocol: one side needs updating. */
    val versionMismatch: Boolean,
)

data class HostsState(
    val core: String = "core ${CoreInfo.version}",
    val hosts: List<Host> = emptyList(),
    val unreached: List<Unreached> = emptyList(),
    /** This device, once a host has said who it is. */
    val me: String? = null,
    /** Whether the core has said which hosts there are: until then the lists are empty for want of news. */
    val loaded: Boolean = false,
)

sealed interface Path {
    data object Direct : Path

    data class Relayed(
        val region: String,
    ) : Path
}

enum class Liveness { Live, Unresponsive, Dead }

/** Where a session works: beside the user, in a worktree of its own, or in a throwaway copy. */
enum class WorkspaceMode { Direct, Worktree, Snapshot }

/** A session of a host as the Inbox lists it. */
data class SessionSummary(
    val host: String,
    val id: String,
    val title: String,
    val agent: String,
    val workspace: String,
    val workspaceMode: WorkspaceMode,
    /** The branch (jj: bookmark) a worktree came from, which it lands on. */
    val landsOn: String?,
    /** `host/session` of the session that spawned it. */
    val parent: String?,
    /** The parallel run it is a member of. */
    val run: RunRef?,
    val liveness: Liveness,
    val runningTurn: Int?,
    val endedTurn: Int?,
    val queued: Int,
    val approvals: Int,
    val updatedAtMs: Long,
)

enum class ChoiceKind { AllowOnce, AllowAlways, RejectOnce, RejectAlways, Other }

data class Choice(
    val id: String,
    val label: String,
    val kind: ChoiceKind,
) {
    /** It says no, this time or every time. */
    val rejects: Boolean get() = kind == ChoiceKind.RejectOnce || kind == ChoiceKind.RejectAlways

    /** It answers every later time too, not just this one. */
    val lasting: Boolean get() = kind == ChoiceKind.AllowAlways || kind == ChoiceKind.RejectAlways
}

/** An approval an agent waits for. */
data class Approval(
    val host: String,
    val session: String,
    val requestId: String,
    val fenceEpoch: Int,
    val title: String,
    val summary: String?,
    val command: String?,
    val cwd: String?,
    val choices: List<Choice>,
    val expiresAtMs: Long,
)

data class Terminal(
    val id: Int,
    val name: String?,
    val title: String,
    val argv: List<String>,
    val cwd: String,
    val cols: Int,
    val rows: Int,
    val status: String?,
    /** How it ended, once it did. */
    val ended: String?,
    /** The session it belongs to, if it is one's. */
    val belongs: Belongs? = null,
)

/** A terminal's session, and how it is that session's. */
data class Belongs(
    val session: String,
    /** Its companion shell; else a terminal its agent runs. */
    val companion: Boolean,
    /** The companion's start, which stopping it names. */
    val shell: String?,
)

/** How asking for a session's shell came out. */
sealed interface ShellResult {
    /** This terminal; [created]: just started for it. */
    data class Opened(
        val terminal: Int,
        val created: Boolean,
    ) : ShellResult

    /** It has several: which to show is the user's. */
    data class Choose(
        val terminals: List<Int>,
    ) : ShellResult

    /** One may still be starting: asking again finds it. */
    data object Unknown : ShellResult

    data class Failed(
        val why: String,
    ) : ShellResult
}

/** A host's terminals, or why they cannot be listed now. */
data class HostTerminals(
    val terminals: List<Terminal> = emptyList(),
    val unavailable: String? = null,
)

/** A blob a view names: pull it with its size. */
data class BlobRef(
    val host: String,
    val blob: String,
    val size: Long,
)

sealed interface Block {
    data class Text(
        val text: String,
    ) : Block

    data class Thinking(
        val text: String,
    ) : Block

    data class Image(
        val ref: BlobRef,
        val mime: String,
        val width: Int?,
        val height: Int?,
    ) : Block

    data class Audio(
        val ref: BlobRef,
        val mime: String,
    ) : Block

    data class Link(
        val uri: String,
        val name: String,
    ) : Block

    data class Resource(
        val uri: String,
        /** What a person calls it: a mention's path, else the URI's last part. */
        val name: String,
        val mime: String?,
        val text: String?,
        val ref: BlobRef?,
    ) : Block

    data class Skill(
        val name: String,
    ) : Block
}

sealed interface ToolOutput {
    data class Content(
        val block: Block,
    ) : ToolOutput

    /** Changed files, `op path` each, and the patch when there is one. */
    data class Diff(
        val files: List<String>,
        val patch: String?,
    ) : ToolOutput

    data class Terminal(
        val id: String,
    ) : ToolOutput

    data class Session(
        val id: String,
    ) : ToolOutput
}

data class PlanItem(
    val content: String,
    /** `pending`, `in_progress`, `completed` or the agent's word. */
    val status: String,
    val priority: String,
)

enum class Role { User, Agent, Session }

sealed interface Entry {
    data class Message(
        val role: Role,
        val from: String?,
        val blocks: List<Block>,
    ) : Entry

    data class ToolCall(
        val title: String,
        val kind: String,
        /** `pending`, `in_progress`, `completed`, `failed` or the agent's word. */
        val status: String,
        val input: String?,
        val locations: List<Location>,
        val output: List<ToolOutput>,
    ) : Entry

    data class Plan(
        val items: List<PlanItem>,
        val markdown: String?,
    ) : Entry

    /** A terminal the agent ran; a tool call may show it by [id]. */
    data class Command(
        val id: String,
        val command: String?,
        val cwd: String?,
        val output: String,
        val truncated: Boolean,
        val exit: String?,
    ) : Entry

    data class Compaction(
        val status: String,
        val summary: List<Block>,
        val error: String?,
    ) : Entry

    data class Asked(
        val title: String,
        val summary: String?,
    ) : Entry

    /** How a question was settled; no [choice] when no one chose. */
    data class Decided(
        val choice: String?,
        val kind: ChoiceKind?,
        val byDevice: String?,
    ) : Entry

    data class Subagent(
        val title: String?,
        val description: String?,
        val activity: String?,
    ) : Entry

    data class Notice(
        val severity: String,
        val title: String,
        val description: String?,
    ) : Entry

    data class Attachment(
        val ref: BlobRef,
        val mime: String,
    ) : Entry

    /**
     * A turn ended here, at [at] by the host's clock (Unix milliseconds),
     * after [elapsedMs] when that is known. Not drawn: it closes the turn.
     */
    data class TurnEnd(
        val at: Long,
        val elapsedMs: Long?,
    ) : Entry
}

/** A place a tool call worked on: a path of the host, and a line of it. */
data class Location(
    val path: String,
    val line: Int?,
) {
    /** Its last part, whichever separator the host uses. */
    val name: String get() = path.substringAfterLast('/').substringAfterLast('\\')

    val shown: String get() = line?.let { "$path:$it" } ?: path
}

data class TimelineRow(
    val key: String,
    val entry: Entry,
)

sealed interface Phase {
    /** Reading what the phone kept. */
    data object Loading : Phase

    /** Fetching what happened since. */
    data object Syncing : Phase

    data object Live : Phase

    /** The agent is not running; the session can be resumed. */
    data object Settled : Phase

    /** The host is out of reach: what the phone kept. */
    data object Offline : Phase

    /** Deleted on the host. */
    data object Gone : Phase

    data class Failed(
        val why: String,
    ) : Phase
}

data class QueuedPrompt(
    val id: String,
    val turn: Int,
    val blocks: List<Block>,
)

enum class ConfigCategory { Mode, Model, ModelConfig, Speed, ThoughtLevel, Other }

data class ConfigChoice(
    val value: String,
    val name: String,
    val description: String?,
    /** The agent's name for the group it is in, if it groups. */
    val group: String?,
)

sealed interface ConfigKind {
    data class Select(
        val current: String,
        val choices: List<ConfigChoice>,
    ) : ConfigKind

    data class Switch(
        val on: Boolean,
    ) : ConfigKind
}

/** One of the agent's settings: its mode, its model and the like. */
data class ConfigOption(
    val id: String,
    val name: String,
    val description: String?,
    val category: ConfigCategory?,
    val kind: ConfigKind,
)

/** Why a turn ended. */
sealed interface Stop {
    data object EndTurn : Stop

    data object MaxTokens : Stop

    data object MaxTurnRequests : Stop

    data object Refusal : Stop

    data object Cancelled : Stop

    data class Error(
        val why: String?,
    ) : Stop

    data class Other(
        val reason: String,
    ) : Stop
}

/**
 * Folds terminals into the tool calls that show them: those leave the
 * rows and come back keyed by ID. A terminal no tool call names stays.
 */
fun foldTerminals(rows: List<TimelineRow>): Pair<List<TimelineRow>, Map<String, Entry.Command>> {
    val named =
        rows.flatMapTo(HashSet()) { row ->
            (row.entry as? Entry.ToolCall)
                ?.output
                .orEmpty()
                .filterIsInstance<ToolOutput.Terminal>()
                .map { it.id }
        }
    val terminals =
        rows
            .mapNotNull {
                (it.entry as? Entry.Command)?.takeIf { command ->
                    command.id in named
                }
            }.associateBy { it.id }
    return rows.filterNot { (it.entry as? Entry.Command)?.id in terminals } to terminals
}

/** An open session, whole. */
data class SessionState(
    val host: String,
    val id: String,
    val phase: Phase = Phase.Loading,
    val title: String? = null,
    /** `running`, `idle`, `requires_action` or the agent's word. */
    val activity: String? = null,
    val runningTurn: Int? = null,
    val lastStop: Stop? = null,
    /** In order; terminals a tool call shows are left out, see [terminals]. */
    val timeline: List<TimelineRow> = emptyList(),
    /** The terminals tool calls show, by ID. */
    val terminals: Map<String, Entry.Command> = emptyMap(),
    val config: List<ConfigOption> = emptyList(),
    val approvals: List<Approval> = emptyList(),
    val queued: List<QueuedPrompt> = emptyList(),
    /** Why the agent last would not reopen its session, while that stands. */
    val unopened: Unopened? = null,
    /** How it ended for good, if it did: it never runs again. */
    val closed: Closed? = null,
)

/** How a session ended for good. */
sealed interface Closed {
    /** Its work is [commit], in branch (jj: bookmark) [into]. */
    data class Landed(
        val commit: String,
        val into: String,
    ) : Closed

    /** Its worktree was thrown away; in jj, its change [kept] was kept. */
    data class Discarded(
        val kept: String?,
    ) : Closed
}

/** The agent refused to reopen the session bound to this one, in its own [why]. */
data class Unopened(
    val why: String,
    /** Gone for good: a new session goes on, resuming will not. */
    val gone: Boolean,
)

/** A file to send with a prompt, uploaded already. */
data class Attachment(
    val blob: String,
    val size: Long,
    val mime: String,
    val name: String,
)

data class SearchHit(
    val session: String,
    val message: String,
    val snippet: String,
)

/** A host's answer to a call. */
sealed interface Outcome {
    data object Done : Outcome

    data class Created(
        val session: String,
    ) : Outcome

    data class Turn(
        val turn: Int,
        val queued: Boolean,
    ) : Outcome

    data class Hits(
        val hits: List<SearchHit>,
    ) : Outcome

    /** What a picker's query found. */
    data class Files(
        val found: FilesFound,
    ) : Outcome

    /** The sessions an agent keeps itself; all of them unless [complete] is false. */
    data class Importable(
        val sessions: List<AgentSession>,
        val complete: Boolean,
    ) : Outcome

    /** Decided elsewhere, or superseded. */
    data object Stale : Outcome

    data class ChangesPage(
        val changes: Changes,
    ) : Outcome

    data class Landed(
        val landed: Landing,
    ) : Outcome

    /** What discarding the worktree would lose now. */
    data class Discarding(
        val risk: AtRisk,
    ) : Outcome

    /**
     * The session is deleted; its shells [kept] run on, as the user's own; those in [failed] could not be
     * stopped or kept; [phase], where the host is with them.
     */
    data class Deleted(
        val kept: List<Int>,
        val failed: List<String>,
        val phase: CleanupPhase,
    ) : Outcome

    /** The session's companion shell. */
    data class Shell(
        val shell: ShellResult,
    ) : Outcome

    /** The worktree is gone and the session closed; in jj, its change [kept] is kept. */
    data class Discarded(
        val kept: String?,
    ) : Outcome

    /** The host keeps the run [id], as [Collie.runs] shows it. */
    data class RunKept(
        val id: String,
    ) : Outcome

    data class Summary(
        val summary: RunSummary,
    ) : Outcome

    /** The host's streamer serves its screen, [width] × [height] pixels, at this HTTP port. */
    data class Screen(
        val port: Int,
        val width: Int,
        val height: Int,
        /** This start's hold on the screen, which pairing and stopping name. */
        val hold: ULong,
    ) : Outcome

    /** Refused, for [why]; [detail] is the host's own account, in English, for logs. */
    data class Refused(
        val why: Why,
        val detail: String,
    ) : Outcome
}

/** A session an agent keeps itself, which its host could import. */
data class AgentSession(
    /** The agent's own ID for it: what importing names. */
    val id: String,
    val cwd: String,
    val title: String?,
    /** Unix milliseconds, if the agent said when it was last active. */
    val updated: Long?,
    /** The Collie session it already is, if it was imported. */
    val imported: String?,
)

/** Why a request was refused, for the app to say in its own words. */
sealed interface Why {
    data class NoSuchAgent(
        val agent: String,
    ) : Why

    data class NotADirectory(
        val path: String,
    ) : Why

    data class NoSuchRepository(
        val repo: String,
    ) : Why

    data class NoSuchHost(
        val host: String,
    ) : Why

    data class UnreachableHost(
        val host: String,
    ) : Why

    data object NoSuchSession : Why

    data object SessionNotLive : Why

    data object SessionLive : Why

    data object SessionStarting : Why

    data object HostStarting : Why

    data object WorkerGone : Why

    /** The session's worker did not answer in time; it may yet carry the command out. */
    data object WorkerSilent : Why

    data object LaunchFailed : Why

    data object NoSuchApproval : Why

    data object TurnNotRunning : Why

    /** The agent refused or failed: the detail has its words. */
    data object Agent : Why

    /** The agent does not list the sessions it keeps. */
    data object NoListing : Why

    data object LinkLost : Why

    data object DirectPathOnly : Why

    data object NoScreen : Why

    data object ScreenOff : Why

    data object ScreenBusy : Why

    data object ScreenFailed : Why

    data object BadPin : Why

    data object PairingFailed : Why

    data object SearchFailed : Why

    /** The session works in no repository: it has no changes to tell. */
    data object NotARepository : Why

    /** Only a session in a worktree of its own lands or is discarded. */
    data object NotAWorktree : Why

    /** Its work landed or its worktree was discarded. */
    data object SessionClosed : Why

    /** Landing, discarding, renaming, resuming or deleting it is under way. */
    data object SessionBusy : Why

    /** A title is one line of at most 200 characters. */
    data object BadTitle : Why

    /** A session with this ID was deleted on the host: none is made under it again. */
    data object SessionDeleted : Why

    /** A snapshot is the run's copy: no shell is opened in it. */
    data object NoShellHere : Why

    /** A shell runs in the worktree that closing would remove. */
    data object ShellsOpen : Why

    /** Another live session works in the same workspace. */
    data object WorkspaceShared : Why

    /** Other sessions, running or not, work inside this session's snapshot. */
    data object SnapshotInUse : Why

    /** Its collaboration tree has as many sessions alive on the host as one may. */
    data object TreeFull : Why

    /** The workspace changed since its changes, or what discarding it loses, were shown. */
    data object WorkspaceChanged : Why

    /** The base names no commit of the repository on the host; nothing is fetched. */
    data class NoSuchBase(
        val base: String,
    ) : Why

    data object NoSuchRun : Why

    /** A run with this ID was asked for with other parameters. */
    data object RunDiffers : Why

    /** A run has no member, or more than the host allows. */
    data object RunSize : Why

    /** The run's members may still start, or have sessions. */
    data object RunInUse : Why

    data object NotServed : Why

    data object Other : Why
}

/** Where a host is with the shells of a session deleted on it. */
enum class CleanupPhase {
    /** Not all seen to; the host goes on trying on its own. */
    InProgress,

    /** Not all seen to, and given up on: only the person's retry tries again. */
    Exhausted,

    Settled,
}

/**
 * How deleting [session] from this device came out on [host], told apart from the delete's answer:
 * when the host stopped trying on its own, or when looked up after that answer was lost.
 */
data class ShellsSeenTo(
    val host: String,
    val session: String,
    val end: DeleteEnd,
)

/** How a delete from this device ended. */
sealed interface DeleteEnd {
    /** Deleted: [failed] says what is still not seen to, empty once all are. */
    data class Shells(
        val failed: List<String>,
        val phase: CleanupPhase,
    ) : DeleteEnd

    /** The host says the session was never deleted (it is still there), or knows no deletion of it. */
    data class NotDeleted(
        val refused: Outcome.Refused,
    ) : DeleteEnd
}
