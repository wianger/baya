package dev.wianger.baya

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Handler
import android.os.Looper
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.EventChannel

/**
 * Watches Android's active default network transport (Wi-Fi <-> Cellular 5G/LTE)
 * and emits transport changes to Flutter so [HostConnection] can pre-warm and
 * hot-swap encrypted Noise_IKpq sockets with zero visible interruption.
 */
object NetworkMonitor {
    private const val CHANNEL = "dev.wianger.baya/network"
    private val main = Handler(Looper.getMainLooper())
    private var manager: ConnectivityManager? = null
    private var callback: ConnectivityManager.NetworkCallback? = null

    fun attach(context: Context, messenger: BinaryMessenger) {
        val cm = context.applicationContext.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            ?: return
        manager = cm
        EventChannel(messenger, CHANNEL).setStreamHandler(object : EventChannel.StreamHandler {
            override fun onListen(arguments: Any?, events: EventChannel.EventSink?) {
                if (events == null) return
                unregister()
                var lastKind: String? = null
                fun emit(kind: String) {
                    if (kind == lastKind) return
                    lastKind = kind
                    main.post { events.success(kind) }
                }
                val cb = object : ConnectivityManager.NetworkCallback() {
                    override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                        val kind = when {
                            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
                            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
                            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
                            else -> "other"
                        }
                        emit(kind)
                    }

                    override fun onLost(network: Network) {
                        val active = cm.activeNetwork
                        val caps = active?.let { cm.getNetworkCapabilities(it) }
                        if (caps == null) {
                            emit("lost")
                        }
                    }
                }
                callback = cb
                try {
                    cm.registerDefaultNetworkCallback(cb)
                } catch (_: Exception) {
                    // Best-effort network monitoring.
                }
            }

            override fun onCancel(arguments: Any?) {
                unregister()
            }
        })
    }

    fun detach() {
        unregister()
        manager = null
    }

    private fun unregister() {
        val cb = callback ?: return
        callback = null
        try {
            manager?.unregisterNetworkCallback(cb)
        } catch (_: Exception) {
            // Already unregistered.
        }
    }
}
