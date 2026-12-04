package dev.wianger.cockpit.core.notify

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.pm.PackageManager
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import dev.wianger.cockpit.core.Liveness
import dev.wianger.cockpit.core.R
import dev.wianger.cockpit.core.SessionSummary

/**
 * A live update for every turn running while the core runs: promoted
 * ongoing notifications on Android 16, plain ongoing ones before. Each
 * times out unless refreshed, so none outlives a process that died.
 */
internal class Turns(
    private val context: Context,
) {
    private var shown = emptySet<Pair<String, String>>()

    fun show(sessions: List<SessionSummary>) {
        val manager = NotificationManagerCompat.from(context)
        val running = sessions.filter { it.runningTurn != null && it.liveness == Liveness.Live }
        val now = running.map { it.host to it.id }.toSet()
        for ((host, id) in shown - now) manager.cancel(tag(host), id.hashCode())
        shown = now
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        channel()
        for (session in running) manager.notify(tag(session.host), session.id.hashCode(), build(session))
    }

    private fun build(session: SessionSummary) =
        NotificationCompat
            .Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_cockpit)
            .setContentTitle(session.title.ifEmpty { session.agent })
            .setContentText(
                if (session.approvals > 0) {
                    context.resources.getQuantityString(R.plurals.turn_waiting, session.approvals, session.approvals)
                } else {
                    context.getString(R.string.turn_running, session.runningTurn ?: 0, session.agent)
                },
            ).setSubText(session.host)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setRequestPromotedOngoing(true)
            .setStyle(NotificationCompat.ProgressStyle().setProgressIndeterminate(true))
            .setTimeoutAfter(STALE_MS)
            .setContentIntent(ApprovalNotifications.openSession(context, session.host, session.id))
            .build()

    private fun channel() =
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, context.getString(R.string.channel_turns), NotificationManager.IMPORTANCE_LOW),
        )

    private fun tag(host: String) = "turn:$host"

    private companion object {
        const val CHANNEL = "turns"

        /** A turn not heard of for this long is taken down. */
        const val STALE_MS = 10 * 60 * 1000L
    }
}
