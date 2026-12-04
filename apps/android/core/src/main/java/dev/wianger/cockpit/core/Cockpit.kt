package dev.wianger.cockpit.core

import android.content.Context
import android.util.Log
import dev.wianger.cockpit.ffi.Answer
import dev.wianger.cockpit.ffi.ApprovalView
import dev.wianger.cockpit.ffi.CockpitCore
import dev.wianger.cockpit.ffi.CoreListener
import dev.wianger.cockpit.ffi.HostView
import dev.wianger.cockpit.ffi.PushView
import dev.wianger.cockpit.ffi.SessionPatch
import dev.wianger.cockpit.ffi.SessionRow
import dev.wianger.cockpit.ffi.TermView
import dev.wianger.cockpit.ffi.UnreachedView
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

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
    val push: Push,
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
)

sealed interface Path {
    data object Direct : Path

    data class Relayed(
        val region: String,
    ) : Path
}

sealed interface Push {
    data object None : Push

    data object Registered : Push

    data class Refused(
        val reason: String,
    ) : Push
}

/**
 * The process's one Rust core: every host of the Tailnet and what they
 * say, as `StateFlow`s. Started on first use with the app's files.
 */
class Cockpit private constructor(
    dataDir: String,
) {
    private val hostsState = MutableStateFlow(HostsState())
    val hosts: StateFlow<HostsState> = hostsState.asStateFlow()

    private val core = CockpitCore.start(dataDir, Listener())

    /** Links to [address], an IP address or MagicDNS name, from now on. */
    fun addHost(address: String) = core.addHost(address)

    fun removeHost(address: String) = core.removeHost(address)

    fun setPushToken(token: String?) = core.setPushToken(token)

    private inner class Listener : CoreListener {
        override fun onHosts(
            hosts: List<HostView>,
            unreached: List<UnreachedView>,
        ) {
            hostsState.value =
                hostsState.value.copy(
                    hosts = hosts.map(::host),
                    unreached = unreached.map { Unreached(it.address, it.problem, it.versionMismatch) },
                )
        }

        // The Inbox, sessions and terminals take these in the views of P7
        // step 4; until then they are logged.
        override fun onSessions(
            host: String,
            upserted: List<SessionRow>,
            removed: List<String>,
        ) = log("sessions of $host: ${upserted.size} changed, ${removed.size} gone")

        override fun onApprovals(approvals: List<ApprovalView>) = log("${approvals.size} approvals waiting")

        override fun onAnswer(
            ticket: ULong,
            answer: Answer,
        ) = log("answer $ticket: $answer")

        override fun onSession(patch: SessionPatch) = log("session ${patch.session}: ${patch.changed.size} changed")

        override fun onTerms(
            host: String,
            terms: List<TermView>,
            unavailable: String?,
        ) = log("terminals of $host: ${terms.size} ${unavailable.orEmpty()}")

        override fun onTermStarted(
            ticket: ULong,
            term: UInt?,
            error: String?,
        ) = log("terminal $ticket: $term ${error.orEmpty()}")

        override fun onTermDetached(
            host: String,
            term: UInt,
            why: String,
        ) = log("terminal $term of $host detached: $why")

        override fun onUploaded(
            ticket: ULong,
            blob: String?,
            error: String?,
        ) = log("upload $ticket: $blob ${error.orEmpty()}")

        override fun onBlob(
            ticket: ULong,
            bytes: ByteArray?,
            error: String?,
        ) = log("blob $ticket: ${bytes?.size} ${error.orEmpty()}")
    }

    companion object {
        private const val TAG = "Cockpit"

        @Volatile
        private var instance: Cockpit? = null

        fun get(context: Context): Cockpit =
            instance ?: synchronized(this) {
                instance ?: Cockpit(context.applicationContext.filesDir.absolutePath).also { instance = it }
            }

        private fun log(message: String) {
            Log.i(TAG, message)
        }

        private fun host(view: HostView) =
            Host(
                id = view.id,
                label = view.label,
                address = view.address,
                linked = view.linked,
                path =
                    when (view.direct) {
                        null -> null
                        true -> Path.Direct
                        false -> Path.Relayed(view.relayRegion.orEmpty())
                    },
                rttMs = view.rttMs?.toInt(),
                agents = view.agents,
                push =
                    when (val push = view.push) {
                        PushView.Unknown -> Push.None
                        PushView.Registered -> Push.Registered
                        is PushView.Refused -> Push.Refused(push.reason)
                    },
            )
    }
}
