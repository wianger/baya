package dev.wianger.cockpit.core

import android.util.Log
import dev.wianger.cockpit.ffi.HostEvent
import dev.wianger.cockpit.ffi.HostLink
import dev.wianger.cockpit.ffi.HostListener
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/** How the phone stands with one host of the Tailnet. */
data class HostsState(
    val core: String = "",
    /** The host's ID once linked. */
    val hostId: String? = null,
    val connecting: Boolean = false,
    /** The other hosts and the push relay, as the host names them. */
    val others: List<TailnetDevice> = emptyList(),
    /** `null` until the host says; a DERP region when relayed. */
    val path: Path? = null,
    val rttMs: Int? = null,
    val push: Push = Push.None,
    /** The host's build when it speaks another protocol version. */
    val mismatch: String? = null,
    val lastError: String? = null,
)

/** A device of the Tailnet in a Cockpit role. */
data class TailnetDevice(
    val id: String,
    val label: String,
    val addrs: List<String>,
    /** `host` or `relay`. */
    val role: String,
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
 * The light link of P6: one host over the Tailnet, its welcome, the path
 * and the push registration. One per process; P7 replaces it with the
 * full core.
 */
class HostsController private constructor() {
    private val mutableState = MutableStateFlow(HostsState(core = "core ${CoreInfo.version}"))
    val state: StateFlow<HostsState> = mutableState.asStateFlow()

    private val link =
        HostLink(
            object : HostListener {
                override fun onEvent(event: HostEvent) = apply(event)
            },
        )

    /** Links to the host at [address], an IP address or MagicDNS name. */
    fun connect(address: String) {
        mutableState.update { HostsState(core = it.core, connecting = true) }
        link.connect(address)
    }

    fun disconnect() = link.disconnect()

    fun registerPush(
        token: String,
        pushKey: ByteArray,
        kid: ByteArray,
    ) = link.registerPush(token, pushKey, kid)

    private fun apply(event: HostEvent) {
        Log.i(TAG, event.toString())
        mutableState.update { state ->
            when (event) {
                is HostEvent.Connected ->
                    state.copy(hostId = event.hostId, connecting = false, lastError = null)
                is HostEvent.Hosts ->
                    state.copy(others = event.hosts.map { TailnetDevice(it.id, it.label, it.addrs, it.role) })
                is HostEvent.Path ->
                    state.copy(path = event.relayRegion?.let { Path.Relayed(it) } ?: Path.Direct)
                is HostEvent.Rtt -> state.copy(rttMs = event.ms.toInt())
                is HostEvent.PushRegistered -> state.copy(push = Push.Registered)
                is HostEvent.PushRefused -> state.copy(push = Push.Refused(event.reason))
                is HostEvent.VersionMismatch ->
                    state.copy(connecting = false, mismatch = event.peerBuild)
                is HostEvent.Disconnected ->
                    state.copy(
                        hostId = null,
                        connecting = false,
                        path = null,
                        rttMs = null,
                        lastError = event.reason,
                    )
            }
        }
    }

    companion object {
        private const val TAG = "CockpitHosts"

        @Volatile
        private var instance: HostsController? = null

        fun get(): HostsController =
            instance ?: synchronized(this) {
                instance ?: HostsController().also { instance = it }
            }
    }
}
