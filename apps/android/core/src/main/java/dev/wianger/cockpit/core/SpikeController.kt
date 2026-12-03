package dev.wianger.cockpit.core

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import dev.wianger.cockpit.ffi.Spike
import dev.wianger.cockpit.ffi.SpikeEvent
import dev.wianger.cockpit.ffi.SpikeListener
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/** What the P3 spike screen shows. Replaced by the real core in P7. */
data class SpikeState(
    val identity: String = "",
    val host: String? = null,
    val enrolled: Boolean = false,
    val connected: Boolean = false,
    val path: String = "",
    val seq: Long = -1,
    val gaps: Long = 0,
    val maxStallMs: Long = 0,
    /** Host label and build when the host speaks another protocol version. */
    val mismatch: Pair<String, String>? = null,
    val log: List<String> = emptyList(),
)

/**
 * Drives the P3 real-device spike (design P3): enrollment with a TEE-signed
 * host certificate, then a connection followed across network changes.
 * One per process.
 */
class SpikeController private constructor(
    context: Context,
) {
    private val mutableState = MutableStateFlow(SpikeState())
    val state: StateFlow<SpikeState> = mutableState.asStateFlow()

    /** Connect as soon as an enrollment succeeds (automation from adb). */
    @Volatile
    private var connectAfterEnroll = false

    private val listener =
        object : SpikeListener {
            override fun onEvent(event: SpikeEvent) = apply(event)
        }

    private val key = KeystoreAdminKey(KEY_ALIAS)
    private val spike = Spike("${Build.MANUFACTURER} ${Build.MODEL}".take(32), key, listener)

    init {
        val identity = "core ${CoreInfo.version} · ${spike.identity()} · key in ${key.securityLevel()}"
        mutableState.update { it.copy(identity = identity) }
        context
            .getSystemService(ConnectivityManager::class.java)
            .registerDefaultNetworkCallback(
                object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) = changed("network available: $network")

                    override fun onLost(network: Network) = changed("network lost: $network")
                },
            )
    }

    private fun changed(line: String) {
        log(line)
        spike.networkChanged()
    }

    fun enroll(
        ticket: String,
        thenConnect: Boolean = false,
    ) {
        connectAfterEnroll = thenConnect
        mutableState.update { it.copy(mismatch = null) }
        spike.enroll(ticket)
    }

    fun connect() {
        mutableState.update { it.copy(mismatch = null, seq = -1, gaps = 0, maxStallMs = 0) }
        spike.connect()
    }

    fun disconnect() = spike.disconnect()

    private fun log(line: String) = mutableState.update { it.copy(log = (it.log + line).takeLast(LOG_LINES)) }

    private fun apply(event: SpikeEvent) {
        when (event) {
            is SpikeEvent.Log -> log(event.line)
            is SpikeEvent.Enrolled -> {
                mutableState.update { it.copy(host = event.hostLabel, enrolled = true) }
                log("enrolled ${event.hostLabel}")
                if (connectAfterEnroll) connect()
            }
            is SpikeEvent.Connected -> {
                mutableState.update { it.copy(host = event.hostLabel, connected = true) }
                log("connected to ${event.hostLabel}")
            }
            is SpikeEvent.Path -> {
                val kind =
                    if (event.relay) {
                        "relay"
                    } else if (event.localScope) {
                        "direct (LAN)"
                    } else {
                        "direct"
                    }
                val path = "$kind · ${event.rttMs} ms"
                mutableState.update { it.copy(path = path) }
                log("path: $path")
            }
            is SpikeEvent.Tick ->
                mutableState.update {
                    it.copy(
                        seq = event.seq.toLong(),
                        gaps = event.gaps.toLong(),
                        maxStallMs = event.maxStallMs.toLong(),
                    )
                }
            is SpikeEvent.Disconnected -> {
                mutableState.update { it.copy(connected = false) }
                log("disconnected: ${event.reason}")
            }
            is SpikeEvent.VersionMismatch -> {
                mutableState.update { it.copy(connected = false, mismatch = event.hostLabel to event.hostVersion) }
                log("version mismatch: ${event.hostLabel} runs ${event.hostVersion}")
            }
            is SpikeEvent.Failed -> log("${event.what} failed: ${event.error}")
        }
    }

    companion object {
        private const val KEY_ALIAS = "cockpit-admin"
        private const val LOG_LINES = 40

        @Volatile
        private var instance: SpikeController? = null

        fun get(context: Context): SpikeController =
            instance ?: synchronized(this) {
                instance ?: run {
                    AndroidContext.install(context)
                    SpikeController(context.applicationContext).also { instance = it }
                }
            }
    }
}
