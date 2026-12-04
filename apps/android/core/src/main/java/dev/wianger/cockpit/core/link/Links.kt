package dev.wianger.cockpit.core.link

import android.Manifest
import android.app.ForegroundServiceStartNotAllowedException
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Liveness
import dev.wianger.cockpit.core.R
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.launch

/**
 * Keeps the process, and with it the links to the hosts, alive for as
 * long as there are hosts: [LinkService] runs, with a quiet notification
 * saying what the links serve, until the person disconnects there.
 * Coming back to the app connects again.
 *
 * Android only lets an app start a foreground service while it is on
 * screen, after a reboot or after an update, so the service starts as
 * soon as a host is added and simply carries on when the app goes away.
 * Everything here runs on the main thread, as the service's callbacks do.
 */
internal object Links {
    private const val TAG = "CockpitLinks"
    private const val CHANNEL = "links"
    private const val PREFS = "links"
    private const val KEPT = "kept"
    const val NOTIFICATION = 1

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val dismissed = MutableStateFlow(false)

    /** What the links are kept for; `null` lets them go. */
    var current: Hold? = null
        private set

    /** Whether [current] is known: the core has said which hosts there are. */
    var settled = false
        private set

    private var service: LinkService? = null

    fun start(
        app: Context,
        cockpit: Cockpit,
    ) {
        val going =
            combine(cockpit.hosts.filter { it.loaded }, cockpit.inbox, cockpit.approvals) { hosts, inbox, approvals ->
                Hold(
                    hosts = hosts.hosts.size + hosts.unreached.size,
                    turns = inbox.count { it.runningTurn != null && it.liveness == Liveness.Live },
                    approvals = approvals.size,
                )
            }
        scope.launch {
            // Coming back undoes a "disconnect".
            Presences.visible.collect { if (it) dismissed.value = false }
        }
        scope.launch {
            combine(going, dismissed, ::hold)
                .distinctUntilChanged()
                .collect { keep(app, it) }
        }
    }

    /** The person let go of the links until they come back. */
    fun dismiss() {
        dismissed.value = true
    }

    /** Whether the links were kept when the process last knew: what a reboot brings back. */
    fun wanted(context: Context): Boolean = prefs(context).getBoolean(KEPT, false)

    /** Nothing to bring back until the app runs again. */
    fun unwanted(context: Context) = prefs(context).edit { putBoolean(KEPT, false) }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun keep(
        app: Context,
        hold: Hold?,
    ) {
        current = hold
        settled = true
        prefs(app).edit { putBoolean(KEPT, hold != null) }
        val running = service
        when {
            hold == null -> running?.stop()
            running != null -> show(app, hold)
            else -> startService(app)
        }
    }

    /** Starts [LinkService], unless Android does not let the app now. */
    fun startService(context: Context) {
        try {
            ContextCompat.startForegroundService(context, Intent(context, LinkService::class.java))
        } catch (e: ForegroundServiceStartNotAllowedException) {
            // Away already: the links last as long as Android lets the process.
            Log.w(TAG, "the link service could not start", e)
        }
    }

    fun started(service: LinkService) {
        this.service = service
    }

    fun stopped(service: LinkService) {
        if (this.service === service) this.service = null
    }

    private fun show(
        context: Context,
        hold: Hold,
    ) {
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        ) {
            NotificationManagerCompat.from(context).notify(NOTIFICATION, notification(context, hold))
        }
    }

    /** The keeping notification; with no [hold] yet, it says the links are coming up. */
    fun notification(
        context: Context,
        hold: Hold?,
    ): Notification {
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, context.getString(R.string.channel_links), NotificationManager.IMPORTANCE_MIN)
                .apply { description = context.getString(R.string.channel_links_description) },
        )
        val res = context.resources
        val builder =
            NotificationCompat
                .Builder(context, CHANNEL)
                .setSmallIcon(R.drawable.ic_cockpit)
                .setCategory(NotificationCompat.CATEGORY_SERVICE)
                .setOngoing(true)
                .setSilent(true)
                .setOnlyAlertOnce(true)
                .setShowWhen(false)
                .setContentIntent(openApp(context))
                .addAction(0, context.getString(R.string.links_disconnect), DisconnectReceiver.intent(context))
        if (hold == null) return builder.setContentTitle(context.getString(R.string.links_connecting)).build()
        val text =
            listOfNotNull(
                hold.turns.takeIf { it > 0 }?.let { res.getQuantityString(R.plurals.links_turns, it, it) },
                hold.approvals.takeIf { it > 0 }?.let { res.getQuantityString(R.plurals.links_approvals, it, it) },
            ).joinToString(" · ")
        return builder
            .setContentTitle(res.getQuantityString(R.plurals.links_title, hold.hosts, hold.hosts))
            .setContentText(text.ifEmpty { null })
            .build()
    }

    private fun openApp(context: Context): PendingIntent? {
        val launch =
            context.packageManager.getLaunchIntentForPackage(context.packageName)?.apply {
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED
            } ?: return null
        return PendingIntent.getActivity(context, 0, launch, PendingIntent.FLAG_IMMUTABLE)
    }
}
