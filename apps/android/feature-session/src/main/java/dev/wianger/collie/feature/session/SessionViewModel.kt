package dev.wianger.collie.feature.session

import android.content.ContentResolver
import android.net.Uri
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
        val reason: String,
    ) : Notice

    data class TooLarge(
        val name: String,
    ) : Notice

    data object Deleted : Notice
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
        val why: String,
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

    private val notices = Channel<Notice>(Channel.BUFFERED)
    val notice = notices.receiveAsFlow()

    private var nextKey = 0L

    override fun onCleared() = collie.close(host, session)

    /** Reads and uploads a picked file. */
    fun attach(
        resolver: ContentResolver,
        uri: Uri,
    ) {
        val key = nextKey++
        val mime = resolver.getType(uri) ?: "application/octet-stream"
        val name = uri.lastPathSegment?.substringAfterLast('/') ?: "attachment"
        viewModelScope.launch {
            val bytes =
                withContext(Dispatchers.IO) {
                    resolver.openInputStream(uri)?.use { input ->
                        val read = input.readNBytes(MAX_ATTACHMENT + 1)
                        read.takeIf { it.size <= MAX_ATTACHMENT }
                    }
                }
            if (bytes == null) {
                notices.send(Notice.TooLarge(name))
                return@launch
            }
            pendingState.update { it + Pending(key, name, mime, bytes.size.toLong()) }
            val result = collie.upload(host, mime, bytes)
            pendingState.update { list ->
                list.map {
                    if (it.key != key) {
                        it
                    } else {
                        when (result) {
                            is Got.Ok -> it.copy(uploaded = Attachment(result.value, bytes.size.toLong(), mime, name))
                            is Got.Failed -> it.copy(failed = result.why)
                        }
                    }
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
        val turn = state.value.runningTurn
        run(SEND) {
            if (steer && turn != null) {
                collie.steer(host, session, turn, text, attachments)
            } else {
                collie.prompt(host, session, text, attachments)
            }.also { if (it !is Outcome.Refused) pendingState.value = emptyList() }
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
                    is Outcome.Refused -> it + (id to Answer.Failed(choice, outcome.reason))
                    else -> it + (id to Answer.Sent(choice))
                }
            }
        }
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
            is Outcome.Refused -> notices.send(Notice.Refused(outcome.reason))
            else -> {}
        }

    companion object {
        const val SEND = "send"

        /** The host takes no upload larger than this. */
        const val MAX_ATTACHMENT = 32 * 1024 * 1024
    }
}
