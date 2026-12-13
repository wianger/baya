package dev.wianger.collie.feature.session

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.wianger.collie.core.AtRisk
import dev.wianger.collie.core.Changes
import dev.wianger.collie.core.Closed
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.FileChange
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Landing
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.Patch
import dev.wianger.collie.core.SessionSummary
import dev.wianger.collie.core.Why
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** A listing of a session's changes as far as it has come. */
sealed interface Listing {
    data object Asking : Listing

    data class Listed(
        /** Every page had so far: its files, the first page's totals and state. */
        val changes: Changes,
        /** A new listing is on its way; this one shows until it comes. */
        val refreshing: Boolean = false,
        val loadingMore: Boolean = false,
        /** Why the next page could not be had; asking again retries. */
        val moreFailed: Outcome.Refused? = null,
    ) : Listing

    data class Failed(
        val why: Outcome.Refused,
    ) : Listing
}

/** An open file's patch, as far as it has come. */
sealed interface PatchState {
    data object Fetching : PatchState

    data class Ready(
        val patch: Patch,
    ) : PatchState

    data class Failed(
        val why: String,
    ) : PatchState
}

/** Landing or discarding, as far as it has come. */
sealed interface Ending {
    data object Idle : Ending

    /** The land sheet, on the listing of the state [at]. */
    data class Composing(
        val at: String,
        val sending: Boolean = false,
        /** Why the last try was refused; the sheet stays to try again. */
        val failed: Outcome.Refused? = null,
    ) : Ending

    /** What discarding loses is on its way. */
    data object Looking : Ending

    /** What discarding loses, for the user to confirm; [changed]: not what was shown before. */
    data class Confirming(
        val risk: AtRisk,
        val changed: Boolean = false,
        val sending: Boolean = false,
    ) : Ending
}

/** Said once, in a snackbar. */
sealed interface EndNote {
    data class Refused(
        val why: Outcome.Refused,
    ) : EndNote

    /** The worktree changed since its changes were listed. */
    data object Changed : EndNote
}

/**
 * What a session changed in its workspace: one listing at a time, of one state of its files,
 * paged in as the list nears its end; each file opened shows its patch from that state. A
 * stopped worktree session's work lands from here, or its worktree is discarded.
 */
class ChangesViewModel(
    private val collie: Collie,
    val host: String,
    val session: String,
) : ViewModel() {
    /** The session open, so that it closing shows as it happens, here or on another device. */
    private val state = collie.open(host, session)

    /** Closed here: shown before the log's word on it comes. */
    private val closedHere = MutableStateFlow<Closed?>(null)

    /** How the session ended for good, if it did. */
    val closed: StateFlow<Closed?> =
        combine(state, closedHere) { open, here -> open.closed ?: here }
            .stateIn(viewModelScope, SharingStarted.Eagerly, null)

    /** The session as the host lists it: where it works, where it lands, whether it runs. */
    val row: StateFlow<SessionSummary?> =
        collie.inbox
            .map { inbox -> inbox.firstOrNull { it.host == host && it.id == session } }
            .distinctUntilChanged()
            .stateIn(viewModelScope, SharingStarted.Eagerly, null)

    private val endingState = MutableStateFlow<Ending>(Ending.Idle)
    val ending: StateFlow<Ending> = endingState.asStateFlow()

    /** The last land that committed without closing the session, and what became of it. */
    private val landedState = MutableStateFlow<Landing?>(null)
    val landed: StateFlow<Landing?> = landedState.asStateFlow()

    /** The commit message being written: kept across tries, the session's title at first. */
    val message = MutableStateFlow<String?>(null)

    /** Bring the work into the branch it came from, not only commit it. */
    val integrate = MutableStateFlow(true)

    private val noteChannel = Channel<EndNote>(Channel.BUFFERED)
    val notes: Flow<EndNote> = noteChannel.receiveAsFlow()
    private val listingState = MutableStateFlow<Listing>(Listing.Asking)
    val listing: StateFlow<Listing> = listingState.asStateFlow()

    /** The files open, by path, with their patches. */
    private val openState = MutableStateFlow<Map<String, PatchState>>(emptyMap())
    val open: StateFlow<Map<String, PatchState>> = openState.asStateFlow()

    private var asking: Job? = null
    private val fetching = HashMap<String, Job>()

    init {
        refresh()
    }

    /** Lists the changes as they are now; what is open closes, as its patch may differ. */
    fun refresh() {
        asking?.cancel()
        fetching.values.forEach(Job::cancel)
        fetching.clear()
        openState.value = emptyMap()
        listingState.update { (it as? Listing.Listed)?.copy(refreshing = true) ?: Listing.Asking }
        asking =
            viewModelScope.launch {
                listingState.value =
                    when (val outcome = collie.changes(host, session)) {
                        is Outcome.ChangesPage -> Listing.Listed(outcome.changes)
                        is Outcome.Refused -> Listing.Failed(outcome)
                        else -> Listing.Failed(unexpected(outcome))
                    }
            }
    }

    /** The next page, if there is one and none is on its way. */
    fun more() {
        val listed = listingState.value as? Listing.Listed ?: return
        if (!listed.changes.more || listed.loadingMore || listed.refreshing) return
        listingState.value = listed.copy(loadingMore = true, moreFailed = null)
        val had = listed.changes
        asking =
            viewModelScope.launch {
                val outcome = collie.changes(host, session, had.at, had.files.size)
                listingState.value =
                    when (outcome) {
                        is Outcome.ChangesPage ->
                            Listing.Listed(
                                had.copy(files = had.files + outcome.changes.files, more = outcome.changes.more),
                            )
                        is Outcome.Refused -> listed.copy(loadingMore = false, moreFailed = outcome)
                        else -> listed.copy(loadingMore = false, moreFailed = unexpected(outcome))
                    }
            }
    }

    /** Opens [file] and fetches its patch, or closes it, letting go of a patch still on its way. */
    fun toggle(file: FileChange) {
        val at = (listingState.value as? Listing.Listed)?.changes?.at ?: return
        if (file.path in openState.value) {
            fetching.remove(file.path)?.cancel()
            openState.update { it - file.path }
            return
        }
        openState.update { it + (file.path to PatchState.Fetching) }
        fetching[file.path] =
            viewModelScope.launch {
                val shown =
                    when (val got = collie.patch(host, session, at, file)) {
                        is Got.Ok -> PatchState.Ready(got.value)
                        is Got.Failed -> PatchState.Failed(got.why)
                    }
                fetching.remove(file.path)
                openState.update { if (file.path in it) it + (file.path to shown) else it }
            }
    }

    /** Opens the land sheet on the listing shown now. */
    fun composeLand() {
        val at = (listingState.value as? Listing.Listed)?.changes?.at ?: return
        if (endingState.value != Ending.Idle) return
        if (message.value == null) message.value = row.value?.title.orEmpty()
        endingState.value = Ending.Composing(at)
    }

    /** Lands what the listing shown was of, with [message]. */
    fun land() {
        val composing = endingState.value as? Ending.Composing ?: return
        val text = message.value?.trim().orEmpty()
        if (composing.sending || text.isEmpty()) return
        val into = row.value?.landsOn
        endingState.value = composing.copy(sending = true, failed = null)
        viewModelScope.launch {
            when (val outcome = collie.land(host, session, composing.at, text, integrate.value && into != null)) {
                is Outcome.Landed -> {
                    endingState.value = Ending.Idle
                    val landing = outcome.landed
                    val landedIn = landing.into
                    if (landing.closed && landedIn != null) {
                        landedState.value = null
                        closedHere.value = Closed.Landed(landing.commit, landedIn)
                    } else {
                        landedState.value = landing
                    }
                    refresh()
                }
                is Outcome.Refused ->
                    if (outcome.why == Why.WorkspaceChanged) {
                        endingState.value = Ending.Idle
                        noteChannel.send(EndNote.Changed)
                        refresh()
                    } else {
                        endingState.value = composing.copy(sending = false, failed = outcome)
                    }
                else -> endingState.value = composing.copy(sending = false, failed = unexpected(outcome))
            }
        }
    }

    /** Asks what discarding loses, for the user to confirm. */
    fun lookToDiscard() {
        if (endingState.value != Ending.Idle) return
        look(changed = false)
    }

    private fun look(changed: Boolean) {
        endingState.value = Ending.Looking
        viewModelScope.launch {
            when (val outcome = collie.discard(host, session, null)) {
                is Outcome.Discarding -> endingState.value = Ending.Confirming(outcome.risk, changed)
                is Outcome.Refused -> {
                    endingState.value = Ending.Idle
                    noteChannel.send(EndNote.Refused(outcome))
                }
                else -> {
                    endingState.value = Ending.Idle
                    noteChannel.send(EndNote.Refused(unexpected(outcome)))
                }
            }
        }
    }

    /** Discards what the user saw: if the worktree holds more by now, they see that instead. */
    fun discard() {
        val confirming = endingState.value as? Ending.Confirming ?: return
        if (confirming.sending) return
        endingState.value = confirming.copy(sending = true)
        viewModelScope.launch {
            when (val outcome = collie.discard(host, session, confirming.risk.token)) {
                is Outcome.Discarded -> {
                    endingState.value = Ending.Idle
                    landedState.value = null
                    closedHere.value = Closed.Discarded(outcome.kept)
                }
                is Outcome.Refused ->
                    if (outcome.why == Why.WorkspaceChanged) {
                        look(changed = true)
                    } else {
                        endingState.value = Ending.Idle
                        noteChannel.send(EndNote.Refused(outcome))
                    }
                else -> {
                    endingState.value = Ending.Idle
                    noteChannel.send(EndNote.Refused(unexpected(outcome)))
                }
            }
        }
    }

    /** Closes the sheet or dialog, unless what it asked for is on its way. */
    fun dismiss() {
        when (val now = endingState.value) {
            is Ending.Composing -> if (!now.sending) endingState.value = Ending.Idle
            is Ending.Confirming -> if (!now.sending) endingState.value = Ending.Idle
            Ending.Idle, Ending.Looking -> {}
        }
    }

    /** Shuts the session's worker down, so that its work can land. */
    fun shutDown() {
        viewModelScope.launch {
            val outcome = collie.shutDown(host, session)
            if (outcome is Outcome.Refused) noteChannel.send(EndNote.Refused(outcome))
        }
    }

    override fun onCleared() = collie.close(host, session)

    private fun unexpected(outcome: Outcome) = Outcome.Refused(Why.Other, "the host answered $outcome")
}
