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
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Liveness
import dev.wianger.cockpit.core.R
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.transformLatest
import kotlinx.coroutines.launch

/**
 * Keeps the process, and with it the links to the hosts, alive while the
 * app is away and something needs them: [LinkService] runs, with a quiet
 * notification saying why, for as long as [hold] says so.
 *
 * Android only lets an app start a foreground service while it is on
 * screen, so the service starts as soon as something worth keeping opens
 * and simply carries on when the app goes away. Everything here runs on
 * the main thread, as the service's callbacks do.
 */
internal object Links {
    private const val TAG = "CockpitLinks"
    private const val CHANNEL = "links"
    const val NOTIFICATION = 1

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val dismissed = MutableStateFlow(false)

    /** What the links are kept for now; `null` lets them go. */
    var current: Hold? = null
        private set

    /** The hold the service was asked to start for, until it has. */
    private var starting: Hold? = null
    private var service: LinkService? = null

    @OptIn(ExperimentalCoroutinesApi::class)
    fun start(
        app: Context,
        cockpit: Cockpit,
    ) {
        val activity =
            combine(cockpit.hosts, cockpit.inbox, cockpit.approvals, cockpit.views) { hosts, inbox, approvals, views ->
                Activity(
                    hosts = hosts.hosts.size + hosts.unreached.size,
                    turns = inbox.count { it.runningTurn != null && it.liveness == Liveness.Live },
                    approvals = approvals.size,
                    sessions = views.sessions,
                    terminals = views.terminals,
                )
            }
        scope.launch {
            // Coming back undoes a "disconnect".
            Presences.presence.collect { if (it == Presence.Visible) dismissed.value = false }
        }
        scope.launch {
            combine(activity, Presences.presence, dismissed, ::Triple)
                .transformLatest { (activity, presence, dismissed) ->
                    while (true) {
                        val now = System.currentTimeMillis()
                        val hold = hold(activity, presence, dismissed, now)
                        emit(hold)
                        val until = (hold as? Hold.Viewing)?.untilMs ?: break
                        delay(until - now)
                    }
                }.distinctUntilChanged()
                .collect { keep(app, it) }
        }
    }

    /** The person let go of the links until they come back. */
    fun dismiss() {
        dismissed.value = true
    }

    private fun keep(
        app: Context,
        hold: Hold?,
    ) {
        current = hold
        val running = service
        when {
            hold == null -> running?.stop()
            running != null -> show(app, hold)
            starting != null -> starting = hold
            else -> {
                starting = hold
                try {
                    ContextCompat.startForegroundService(app, Intent(app, LinkService::class.java))
                } catch (e: ForegroundServiceStartNotAllowedException) {
                    // Away already: the links last as long as Android lets the process.
                    Log.w(TAG, "the link service could not start", e)
                    starting = null
                }
            }
        }
    }

    /** The service is up: what its notification shows first. */
    fun started(service: LinkService): Hold? {
        this.service = service
        return (current ?: starting).also { starting = null }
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

    fun notification(
        context: Context,
        hold: Hold,
    ): Notification {
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, context.getString(R.string.channel_links), NotificationManager.IMPORTANCE_MIN)
                .apply { description = context.getString(R.string.channel_links_description) },
        )
        val res = context.resources
        val text =
            when (hold) {
                is Hold.Busy ->
                    listOfNotNull(
                        hold.turns.takeIf { it > 0 }?.let { res.getQuantityString(R.plurals.links_turns, it, it) },
                        hold.approvals.takeIf { it > 0 }?.let {
                            res.getQuantityString(
                                R.plurals.links_approvals,
                                it,
                                it,
                            )
                        },
                    )
                is Hold.Viewing ->
                    listOfNotNull(
                        hold.sessions.takeIf { it > 0 }?.let {
                            res.getQuantityString(
                                R.plurals.links_sessions,
                                it,
                                it,
                            )
                        },
                        hold.terminals.takeIf { it > 0 }?.let {
                            res.getQuantityString(
                                R.plurals.links_terminals,
                                it,
                                it,
                            )
                        },
                        hold.untilMs?.let { context.getString(R.string.links_until) },
                    )
            }.joinToString(" · ")
        val builder =
            NotificationCompat
                .Builder(context, CHANNEL)
                .setSmallIcon(R.drawable.ic_cockpit)
                .setContentTitle(res.getQuantityString(R.plurals.links_title, hold.hosts, hold.hosts))
                .setContentText(text)
                .setCategory(NotificationCompat.CATEGORY_SERVICE)
                .setOngoing(true)
                .setSilent(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(openApp(context))
                .addAction(0, context.getString(R.string.links_disconnect), DisconnectReceiver.intent(context))
        val until = (hold as? Hold.Viewing)?.untilMs
        if (until != null) {
            builder
                .setWhen(until)
                .setShowWhen(true)
                .setUsesChronometer(true)
                .setChronometerCountDown(true)
        } else {
            builder.setShowWhen(false)
        }
        return builder.build()
    }

    private fun openApp(context: Context): PendingIntent? {
        val launch =
            context.packageManager.getLaunchIntentForPackage(context.packageName)?.apply {
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED
            } ?: return null
        return PendingIntent.getActivity(context, 0, launch, PendingIntent.FLAG_IMMUTABLE)
    }
}
