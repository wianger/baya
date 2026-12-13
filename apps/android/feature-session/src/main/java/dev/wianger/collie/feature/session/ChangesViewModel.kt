package dev.wianger.collie.feature.session

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.wianger.collie.core.Changes
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.FileChange
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Outcome
import dev.wianger.collie.core.Patch
import dev.wianger.collie.core.Why
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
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

/**
 * What a session changed in its workspace: one listing at a time, of one state of its files,
 * paged in as the list nears its end; each file opened shows its patch from that state.
 */
class ChangesViewModel(
    private val collie: Collie,
    val host: String,
    val session: String,
) : ViewModel() {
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

    private fun unexpected(outcome: Outcome) = Outcome.Refused(Why.Other, "the host answered $outcome")
}
