package dev.wianger.cockpit.core.link

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** "Disconnect" on the keeping notification. */
class DisconnectReceiver : BroadcastReceiver() {
    override fun onReceive(
        context: Context,
        intent: Intent,
    ) = Links.dismiss()

    internal companion object {
        fun intent(context: Context): PendingIntent =
            PendingIntent.getBroadcast(
                context,
                0,
                Intent(context, DisconnectReceiver::class.java),
                PendingIntent.FLAG_IMMUTABLE,
            )
    }
}
