package dev.wianger.collie.core

import android.content.res.Resources

/** "Direct · 12 ms", "Relay · fra · 80 ms", or offline: how the phone reaches [host]. */
fun reach(
    host: Host?,
    resources: Resources,
): String {
    if (host == null || !host.linked) return resources.getString(R.string.host_offline)
    val path =
        when (val path = host.path) {
            null -> null
            Path.Direct -> resources.getString(R.string.host_direct)
            is Path.Relayed -> resources.getString(R.string.host_relay, path.region)
        }
    return listOfNotNull(path, host.rttMs?.let { "$it ms" }).joinToString(" · ")
}
