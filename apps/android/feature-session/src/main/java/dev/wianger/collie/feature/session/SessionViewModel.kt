package dev.wianger.collie.feature.session

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.wianger.collie.core.Approval
import dev.wianger.collie.core.Attachment
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Draft
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.FileRef
import dev.wianger.collie.core.FileSource
import dev.wianger.collie.core.FilesFound
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.SessionState
import dev.wianger.collie.core.ShellResult
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** A file picked for the next prompt: uploading, uploaded, or failed. */
data class Pending(
    val key: Long,
    val name: String,
    val mime: String,
    val size: Long,
    val uploaded: Attachment? = null,
    val failed: String? = null,
    /** Where it was picked from, to read it again after a failure. */
    val uri: Uri? = null,
)

/** A prompt as it is sent: its text and mentions, and its files. */
private data class Submission(
    val draft: Draft,
    val attachments: List<Attachment>,
)

/** What the screen tells the user once. */
sealed interface Notice {
    data object Stale : Notice

    data class Refused(
        val refused: Outcome.Refused,
    ) : Notice

    data class TooLarge(
        val name: String,
    ) : Notice

    /** Deleted; its shells in [failed] could not be stopped or kept, each with why. */
    data class Deleted(
        val failed: List<String>,
    ) : Notice

    /** Its shell: show [terminal]. */
    data class ShellOpened(
        val terminal: Int,
    ) : Notice

    /** It has several shells: the user chooses. */
    data class ChooseShell(
        val terminals: List<Int>,
    ) : Notice

    /** Its shell may still be starting. */
    data object ShellStarting : Notice

    data class ShellFailed(
        val why: String,
    ) : Notice

    /** A session was started in this one's place: open it. */
    data class Started(
        val session: String,
    ) : Notice
}

/** A file the `@` picker offers. */
data class PickHit(
    val file: FileRef,
    /** What the draft shows for it. */
    val shown: String,
    val path: String,
    val dir: Boolean,
    /** Which characters of [path] matched the query. */
    val matched: List<Int>,
) {
    val key: String get() = "$file"

    /** What the viewer opens for it, in [session]. */
    fun source(session: String): FileSource =
        when (val f = file) {
            is FileRef.Workspace -> FileSource.Workspace(session, f.root, f.path)
            is FileRef.Absolute -> FileSource.Absolute(f.path)
        }
}

/** What the `@` picker shows while a query is typed. */
data class Picker(
    val query: String,
    /** What this session's tool calls worked on, latest first. */
    val inPlay: List<PickHit> = emptyList(),
    val hits: List<PickHit> = emptyList(),
    /** Every folder was listed: nothing matching is missing. */
    val complete: Boolean = true,
    /** The host has not answered this query yet: what shows is the last answer, narrowed. */
    val waiting: Boolean = true,
)

/** Where the user's answer to an approval stands, until the approval goes. */
sealed interface Answer {
    val choice: String

    data class Sending(
        override val choice: String,
    ) : Answer

    /** The host took it; the approval leaves once the agent hears. */
    data class Sent(
        override val choice: String,
    ) : Answer

    data class Failed(
        override val choice: String,
        val why: Outcome.Refused,
    ) : Answer
}

/** Holds a session open while its screen exists. */
class SessionViewModel(
    private val collie: Collie,
    val host: String,
    val session: String,
) : ViewModel() {
    val state: StateFlow<SessionState> = collie.open(host, session)

    private val pendingState = MutableStateFlow<List<Pending>>(emptyList())
    val pending: StateFlow<List<Pending>> = pendingState.asStateFlow()

    private val busyState = MutableStateFlow(emptySet<String>())

    /** What is in flight: `send` while a prompt goes out, and the like. */
    val busy: StateFlow<Set<String>> = busyState.asStateFlow()

    private val answersState = MutableStateFlow(emptyMap<String, Answer>())

    /** The user's answers, by approval request ID. */
    val answers: StateFlow<Map<String, Answer>> = answersState.asStateFlow()

    private val unsentState = MutableStateFlow<Draft?>(null)

    /** What was last sent and not known to be taken, and the ID it went with. */
    private var unsentPrompt: Pair<Submission, String>? = null

    /** What a send that failed held, until the composer takes it back. */
    val unsent: StateFlow<Draft?> = unsentState.asStateFlow()

    private val pickerState = MutableStateFlow<Picker?>(null)

    /** The `@` picker, while a query is typed. */
    val picker: StateFlow<Picker?> = pickerState.asStateFlow()

    /** Felt when a chip is swallowed whole: set by the composer showing the draft. */
    var swallowed: () -> Unit = {}

    /**
     * The composer's draft, its mentions and selection: kept here, so it outlives the composer
     * while a mention is previewed in the viewer, or the screen turns.
     */
    internal val draft = DraftState { swallowed() }

    init {
        // What the viewer mentioned goes after what is typed, taken once.
        viewModelScope.launch {
            collie.forComposer(host, session).collect { added ->
                if (added != null) {
                    draft.set(draft.draft + added)
                    collie.tookForComposer(host, session)
                }
            }
        }
    }

    /** Counts the queries asked: an answer to any but the last is dropped. */
    private var asked = 0L

    /** The host's last answer, and the query it answered: refined while the next is on its way. */
    private var found: Pair<String, FilesFound>? = null

    /**
     * Finds the files matching [query] as the user types it after an `@`;
     * `null` closes the picker. What the host last found shows at once,
     * narrowed to [query], until it answers.
     */
    fun find(query: String?) {
        val generation = ++asked
        if (query == null) {
            pickerState.value = null
            return
        }
        val inPlay = inPlay(query)
        pickerState.value =
            Picker(
                query,
                inPlay,
                found?.let { (asked, found) -> hits(found, asked, query, inPlay) }.orEmpty(),
                found?.second?.complete ?: true,
                waiting = true,
            )
        viewModelScope.launch {
            val outcome = collie.findFiles(host, session, query)
            if (generation != asked) return@launch
            when (outcome) {
                is Outcome.Files -> {
                    found = query to outcome.found
                    pickerState.value =
                        Picker(query, inPlay, hits(outcome.found, query, query, inPlay), outcome.found.complete, false)
                }
                else -> {
                    pickerState.update { it?.copy(waiting = false) }
                    report(outcome)
                }
            }
        }
    }

    /** [found]'s hits for [asked], as the host ranked them, narrowed here to [query]. */
    private fun hits(
        found: FilesFound,
        asked: String,
        query: String,
        inPlay: List<PickHit>,
    ): List<PickHit> {
        val shown =
            refine(found.hits, query) { it.path }.map { (hit, matched) ->
                val label = found.roots.getOrNull(hit.root)?.takeIf { hit.root > 0 }
                PickHit(
                    FileRef.Workspace(hit.root, hit.path),
                    "@" + (label?.let { "$it/" } ?: "") + hit.path,
                    hit.path,
                    hit.dir,
                    if (query == asked) hit.matched else matched,
                )
            }
        // A file in play is listed once, under that heading.
        val played = inPlay.map { it.path.replace('\\', '/') }
        return shown.filterNot { hit -> played.any { it == hit.path || it.endsWith("/${hit.path}") } }
    }

    /** The paths this session's tool calls worked on that match [query], latest first. */
    private fun inPlay(query: String): List<PickHit> {
        val paths =
            state.value.timeline
                .asReversed()
                .asSequence()
                .mapNotNull { it.entry as? Entry.ToolCall }
                .flatMap { it.locations }
                .map { it.path }
                .distinct()
                .take(IN_PLAY_LOOKED_AT)
                .toList()
        return refine(paths, query) { it }.take(IN_PLAY_SHOWN).map { (path, matched) ->
            val name = path.substringAfterLast('/').substringAfterLast('\\')
            PickHit(FileRef.Absolute(path), "@$name", path, dir = false, matched)
        }
    }

    /** The composer has the unsent text back. */
    fun tookUnsent() {
        unsentState.value = null
    }

    private val notices = Channel<Notice>(Channel.BUFFERED)
    val notice = notices.receiveAsFlow()

    private var nextKey = 0L

    override fun onCleared() = collie.close(host, session)

    /**
     * Reads and uploads a picked file. It is listed at once, so nothing is
     * sent without it while it is read; dropped meanwhile, it goes no further.
     */
    fun attach(
        resolver: ContentResolver,
        uri: Uri,
    ) {
        val key = nextKey++
        val guessed = uri.lastPathSegment?.substringAfterLast('/') ?: "attachment"
        pendingState.update { it + Pending(key, guessed, "application/octet-stream", size = 0, uri = uri) }

        fun picked() = pendingState.value.any { it.key == key }

        fun change(how: (Pending) -> Pending) {
            pendingState.update { list -> list.map { file -> if (file.key == key) how(file) else file } }
        }
        viewModelScope.launch {
            // All of it off the main thread: a provider may be slow, gone, or refuse.
            val read = withContext(Dispatchers.IO) { readPicked(resolver, uri) }
            val mime = read.mime
            change { it.copy(name = read.name, mime = mime) }
            val bytes =
                when (read) {
                    is Picked.Read -> read.bytes
                    is Picked.TooLarge -> {
                        drop(key)
                        notices.send(Notice.TooLarge(read.name))
                        return@launch
                    }
                    is Picked.Unreadable -> {
                        change { it.copy(failed = read.why) }
                        return@launch
                    }
                }
            if (!picked()) return@launch
            change { it.copy(size = bytes.size.toLong()) }
            val result = collie.upload(host, mime, bytes)
            change {
                when (result) {
                    is Got.Ok -> it.copy(uploaded = Attachment(result.value, bytes.size.toLong(), mime, read.name))
                    is Got.Failed -> it.copy(failed = result.why)
                }
            }
        }
    }

    fun drop(key: Long) = pendingState.update { list -> list.filterNot { it.key == key } }

    /** A file that could not be read or sent, read and sent again. */
    fun retry(
        resolver: ContentResolver,
        key: Long,
    ) {
        val file = pendingState.value.firstOrNull { it.key == key } ?: return
        val uri = file.uri ?: return
        drop(key)
        attach(resolver, uri)
    }

    /** Sends [draft] and the uploaded files: steering the running turn, or as the next prompt. */
    fun send(
        draft: Draft,
        steer: Boolean,
    ): Boolean {
        val files = pendingState.value
        if (files.any { it.uploaded == null }) return false
        val attachments = files.mapNotNull { it.uploaded }
        val sent = files.map { it.key }.toSet()
        val turn = state.value.runningTurn
        // The same prompt sent again keeps its ID: if the host took it before
        // its answer was lost, it does not take it twice. Changed, it is new.
        val submission = Submission(draft, attachments)
        val id = unsentPrompt?.takeIf { it.first == submission }?.second ?: collie.newPromptId()
        run(SEND) {
            if (steer && turn != null) {
                collie.steer(host, session, turn, draft, attachments)
            } else {
                collie.prompt(host, session, id, draft, attachments)
            }.also { outcome ->
                // Sent: the files that went with it leave, not those picked
                // since. Not sent: nothing is lost, the draft goes back to the
                // composer, its mentions with it, and the files stay.
                if (outcome is Outcome.Turn) {
                    pendingState.update { list -> list.filterNot { it.key in sent } }
                    unsentPrompt = null
                } else if (!draft.isBlank) {
                    if (!(steer && turn != null)) unsentPrompt = submission to id
                    unsentState.update { earlier -> earlier?.plus(draft) ?: draft }
                }
            }
        }
        return true
    }

    fun cancel() {
        val turn = state.value.runningTurn ?: return
        run("cancel") { collie.cancel(host, session, turn) }
    }

    fun abort() = run("abort") { collie.abort(host, session) }

    fun shutDown() = run("shutdown") { collie.shutDown(host, session) }

    fun setChoice(
        option: String,
        value: String,
    ) = run("config:$option") { collie.setChoice(host, session, option, value) }

    fun setSwitch(
        option: String,
        on: Boolean,
    ) = run("config:$option") { collie.setSwitch(host, session, option, on) }

    fun resume() = run("resume") { collie.resume(host, session) }

    /**
     * Starts a session with this one's agent, in its directory: how to go
     * on once the agent's own session is gone.
     */
    fun startHere() =
        run("start") {
            val here = collie.inbox.value.find { it.host == host && it.id == session }
            if (here == null) {
                Outcome.Stale
            } else {
                collie
                    .createSession(host, here.agent, here.workspace, repo = null, base = null, mode = null, prompt = "")
                    .also { if (it is Outcome.Created) notices.send(Notice.Started(it.session)) }
            }
        }

    /** Deletes it, stopping its shells tagged in [stopShells] and keeping the others as the user's own. */
    fun delete(stopShells: List<String>) =
        run("delete") {
            collie.delete(host, session, stopShells).also {
                if (it is Outcome.Deleted) notices.send(Notice.Deleted(it.failed))
            }
        }

    /** Its companion shell: shown, chosen among, or opened by its host. */
    fun openShell() =
        run(SHELL) {
            collie.openShell(host, session).also {
                if (it is Outcome.Shell) {
                    notices.send(
                        when (val shell = it.shell) {
                            is ShellResult.Opened -> Notice.ShellOpened(shell.terminal)
                            is ShellResult.Choose -> Notice.ChooseShell(shell.terminals)
                            ShellResult.Unknown -> Notice.ShellStarting
                            is ShellResult.Failed -> Notice.ShellFailed(shell.why)
                        },
                    )
                }
            }
        }

    fun resolve(
        approval: Approval,
        choice: String,
    ) {
        val id = approval.requestId
        // Answers to approvals that have gone are of no more use.
        val open =
            state.value.approvals
                .map { it.requestId }
                .toSet()
        answersState.update { answers -> answers.filterKeys { it in open } + (id to Answer.Sending(choice)) }
        viewModelScope.launch {
            val outcome = collie.resolve(approval, choice)
            // A refusal is said under the answer itself.
            if (outcome !is Outcome.Refused) report(outcome)
            answersState.update {
                when (outcome) {
                    // Settled elsewhere: the approval goes, with nothing of ours to show.
                    Outcome.Stale -> it - id
                    is Outcome.Refused -> it + (id to Answer.Failed(choice, outcome))
                    else -> it + (id to Answer.Sent(choice))
                }
            }
        }
    }

    /** A picked file read: what came of it, its name and type. */
    private sealed interface Picked {
        val name: String
        val mime: String

        data class Read(
            override val name: String,
            override val mime: String,
            val bytes: ByteArray,
        ) : Picked

        /** Measured past [MAX_ATTACHMENT]: said by its provider, or while read. */
        data class TooLarge(
            override val name: String,
            override val mime: String,
        ) : Picked

        data class Unreadable(
            override val name: String,
            override val mime: String,
            val why: String,
        ) : Picked
    }

    /** Reads what [uri] holds, held to [MAX_ATTACHMENT]; blocking, its failures answers. */
    private fun readPicked(
        resolver: ContentResolver,
        uri: Uri,
    ): Picked {
        var name = uri.lastPathSegment?.substringAfterLast('/') ?: "attachment"
        var mime = "application/octet-stream"
        return try {
            mime = resolver.getType(uri) ?: mime
            val (described, size) = described(resolver, uri)
            name = described
            // Said to be too large: refused before reading. A provider that does
            // not say is held to the limit while reading.
            if (size != null && size > MAX_ATTACHMENT) return Picked.TooLarge(name, mime)
            val input = resolver.openInputStream(uri) ?: return Picked.Unreadable(name, mime, "it could not be opened")
            val bytes = input.use { it.readNBytes(MAX_ATTACHMENT + 1) }
            if (bytes.size > MAX_ATTACHMENT) Picked.TooLarge(name, mime) else Picked.Read(name, mime, bytes)
        } catch (e: java.io.IOException) {
            Picked.Unreadable(name, mime, e.message ?: "it could not be read")
        } catch (e: SecurityException) {
            Picked.Unreadable(name, mime, e.message ?: "reading it is not allowed")
        } catch (e: IllegalArgumentException) {
            Picked.Unreadable(name, mime, e.message ?: "it is not there")
        } catch (e: IllegalStateException) {
            Picked.Unreadable(name, mime, e.message ?: "it could not be read")
        }
    }

    /** The name the file's provider shows for it, and its size if the provider knows. */
    private fun described(
        resolver: ContentResolver,
        uri: Uri,
    ): Pair<String, Long?> {
        val columns = arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        val (name, size) =
            resolver.query(uri, columns, null, null, null)?.use { row ->
                if (!row.moveToFirst()) return@use null to null
                val name = row.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 && !row.isNull(it) }
                val size = row.getColumnIndex(OpenableColumns.SIZE).takeIf { it >= 0 && !row.isNull(it) }
                name?.let(row::getString) to size?.let(row::getLong)
            } ?: (null to null)
        return (name?.takeIf { it.isNotBlank() } ?: uri.lastPathSegment?.substringAfterLast('/') ?: "attachment") to
            size
    }

    private fun run(
        what: String,
        call: suspend () -> Outcome,
    ) {
        busyState.update { it + what }
        viewModelScope.launch {
            report(call())
            busyState.update { it - what }
        }
    }

    private suspend fun report(outcome: Outcome) =
        when (outcome) {
            Outcome.Stale -> notices.send(Notice.Stale)
            is Outcome.Refused -> notices.send(Notice.Refused(outcome))
            else -> {}
        }

    companion object {
        const val SEND = "send"

        /** Asking the host for the session's shell. */
        const val SHELL = "shell"

        /** The tool calls' paths looked through for those in play. */
        private const val IN_PLAY_LOOKED_AT = 50

        /** The most files in play the picker shows. */
        private const val IN_PLAY_SHOWN = 5

        /** The host takes no upload larger than this. */
        const val MAX_ATTACHMENT = 32 * 1024 * 1024
    }
}
