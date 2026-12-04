package dev.wianger.cockpit.feature.session

import android.content.ContentResolver
import android.net.Uri
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.wianger.cockpit.core.Approval
import dev.wianger.cockpit.core.Attachment
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Got
import dev.wianger.cockpit.core.Outcome
import dev.wianger.cockpit.core.SessionState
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

/** Holds a session open while its screen exists. */
class SessionViewModel(
    private val cockpit: Cockpit,
    val host: String,
    val session: String,
) : ViewModel() {
    val state: StateFlow<SessionState> = cockpit.open(host, session)

    private val pendingState = MutableStateFlow<List<Pending>>(emptyList())
    val pending: StateFlow<List<Pending>> = pendingState.asStateFlow()

    private val busyState = MutableStateFlow(emptySet<String>())

    /** Request IDs of approvals being decided, and `send` while a prompt goes out. */
    val busy: StateFlow<Set<String>> = busyState.asStateFlow()

    private val notices = Channel<Notice>(Channel.BUFFERED)
    val notice = notices.receiveAsFlow()

    private var nextKey = 0L

    override fun onCleared() = cockpit.close(host, session)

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
            val result = cockpit.upload(host, mime, bytes)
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
                cockpit.steer(host, session, turn, text, attachments)
            } else {
                cockpit.prompt(host, session, text, attachments)
            }.also { if (it !is Outcome.Refused) pendingState.value = emptyList() }
        }
        return true
    }

    fun cancel() {
        val turn = state.value.runningTurn ?: return
        run("cancel") { cockpit.cancel(host, session, turn) }
    }

    fun abort() = run("abort") { cockpit.abort(host, session) }

    fun shutDown() = run("shutdown") { cockpit.shutDown(host, session) }

    fun setChoice(
        option: String,
        value: String,
    ) = run("config:$option") { cockpit.setChoice(host, session, option, value) }

    fun setSwitch(
        option: String,
        on: Boolean,
    ) = run("config:$option") { cockpit.setSwitch(host, session, option, on) }

    fun resume() = run("resume") { cockpit.resume(host, session) }

    fun delete() =
        run("delete") {
            cockpit.delete(host, session).also { if (it == Outcome.Done) notices.send(Notice.Deleted) }
        }

    fun resolve(
        approval: Approval,
        choice: String,
    ) = run(approval.requestId) { cockpit.resolve(approval, choice) }

    private fun run(
        what: String,
        call: suspend () -> Outcome,
    ) {
        busyState.update { it + what }
        viewModelScope.launch {
            when (val outcome = call()) {
                Outcome.Stale -> notices.send(Notice.Stale)
                is Outcome.Refused -> notices.send(Notice.Refused(outcome.reason))
                else -> {}
            }
            busyState.update { it - what }
        }
    }

    companion object {
        const val SEND = "send"

        /** The host takes no upload larger than this. */
        const val MAX_ATTACHMENT = 32 * 1024 * 1024
    }
}
