package dev.wianger.collie.feature.session

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.wianger.collie.core.Approval
import dev.wianger.collie.core.Attachment
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.SessionState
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

    data object Deleted : Notice

    /** A session was started in this one's place: open it. */
    data class Started(
        val session: String,
    ) : Notice
}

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

    private val unsentState = MutableStateFlow<String?>(null)

    /** Text of a send that failed, until the composer takes it back. */
    val unsent: StateFlow<String?> = unsentState.asStateFlow()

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
        val mime = resolver.getType(uri) ?: "application/octet-stream"
        val guessed = uri.lastPathSegment?.substringAfterLast('/') ?: "attachment"
        pendingState.update { it + Pending(key, guessed, mime, size = 0) }

        fun picked() = pendingState.value.any { it.key == key }

        fun change(how: (Pending) -> Pending) {
            pendingState.update { list -> list.map { file -> if (file.key == key) how(file) else file } }
        }
        viewModelScope.launch {
            val (name, size) = withContext(Dispatchers.IO) { described(resolver, uri) }
            change { it.copy(name = name) }
            // Said to be too large: refused before reading. A provider that does
            // not say is held to the limit while reading.
            val bytes =
                if (size != null && size > MAX_ATTACHMENT) {
                    null
                } else {
                    withContext(Dispatchers.IO) {
                        resolver.openInputStream(uri)?.use { input ->
                            val read = input.readNBytes(MAX_ATTACHMENT + 1)
                            read.takeIf { it.size <= MAX_ATTACHMENT }
                        }
                    }
                }
            if (bytes == null) {
                drop(key)
                notices.send(Notice.TooLarge(name))
                return@launch
            }
            if (!picked()) return@launch
            change { it.copy(size = bytes.size.toLong()) }
            val result = collie.upload(host, mime, bytes)
            change {
                when (result) {
                    is Got.Ok -> it.copy(uploaded = Attachment(result.value, bytes.size.toLong(), mime, name))
                    is Got.Failed -> it.copy(failed = result.why)
                }
            }
        }
    }

    fun drop(key: Long) = pendingState.update { list -> list.filterNot { it.key == key } }

    /** Sends [text] and the uploaded files: steering the running turn, or as the next prompt. */
    fun send(
        text: String,
        steer: Boolean,
    ): Boolean {
        val files = pendingState.value
        if (files.any { it.uploaded == null }) return false
        val attachments = files.mapNotNull { it.uploaded }
        val sent = files.map { it.key }.toSet()
        val turn = state.value.runningTurn
        run(SEND) {
            if (steer && turn != null) {
                collie.steer(host, session, turn, text, attachments)
            } else {
                collie.prompt(host, session, text, attachments)
            }.also { outcome ->
                // Sent: the files that went with it leave, not those picked
                // since. Not sent: nothing is lost, the text goes back to the
                // composer and the files stay.
                if (outcome is Outcome.Turn) {
                    pendingState.update { list -> list.filterNot { it.key in sent } }
                } else if (text.isNotBlank()) {
                    unsentState.update { earlier -> listOfNotNull(earlier, text).joinToString("\n\n") }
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

    fun delete() =
        run("delete") {
            collie.delete(host, session).also { if (it == Outcome.Done) notices.send(Notice.Deleted) }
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

        /** The host takes no upload larger than this. */
        const val MAX_ATTACHMENT = 32 * 1024 * 1024
    }
}
