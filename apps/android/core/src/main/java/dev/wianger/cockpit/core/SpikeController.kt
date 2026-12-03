package dev.wianger.cockpit.core

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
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
        // The default network alone misses changes under a VPN: the VPN
        // stays the default while Wi-Fi or cellular beneath it come and
        // go. Follow the best physical network as well (requests exclude
        // VPNs by default).
        val connectivity = context.getSystemService(ConnectivityManager::class.java)
        connectivity.registerDefaultNetworkCallback(watcher("default"))
        connectivity.registerBestMatchingNetworkCallback(
            NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build(),
            watcher("physical"),
            Handler(Looper.getMainLooper()),
        )
    }

    private fun watcher(kind: String) =
        object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = changed("$kind network available: $network")

            override fun onLost(network: Network) = changed("$kind network lost: $network")

            override fun onLinkPropertiesChanged(
                network: Network,
                properties: LinkProperties,
            ) = changed("$kind network $network now ${properties.linkAddresses.joinToString()}")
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

    /** Shown on screen, and in logcat for adb-driven runs. */
    private fun log(line: String) {
        Log.i(TAG, line)
        mutableState.update { it.copy(log = (it.log + line).takeLast(LOG_LINES)) }
    }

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
            is SpikeEvent.Tick -> {
                if (event.seq % TICKS_PER_LOG == 0UL) {
                    Log.i(TAG, "tick ${event.seq} gaps ${event.gaps} max stall ${event.maxStallMs} ms")
                }
                mutableState.update {
                    it.copy(
                        seq = event.seq.toLong(),
                        gaps = event.gaps.toLong(),
                        maxStallMs = event.maxStallMs.toLong(),
                    )
                }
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
        private const val TAG = "CockpitSpike"
        private const val TICKS_PER_LOG = 50UL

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
