package dev.wianger.cockpit.core.link

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Brings the links back after a reboot or an update of the app, if they
 * were kept when the process last ran: Android lets an app start its
 * foreground service from these two broadcasts.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(
        context: Context,
        intent: Intent,
    ) {
        if (intent.action !in ACTIONS) return
        if (Links.wanted(context)) Links.startService(context)
    }

    private companion object {
        val ACTIONS = setOf(Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED)
    }
}
