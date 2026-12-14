package dev.wianger.collie.core.notify

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import dev.wianger.collie.core.Approval
import dev.wianger.collie.core.ChoiceKind
import dev.wianger.collie.core.R

/**
 * Approvals on the lock screen: one notification per request, its choices
 * as actions, decided in the background by [DecideWorker].
 */
internal object ApprovalNotifications {
    const val CHANNEL = "approvals"
    private const val TAG = "approval"

    /** The most choices a notification shows; Android shows three actions. */
    private const val MAX_ACTIONS = 3

    /** How long the outcome of a decision stays up. */
    private const val OUTCOME_MS = 10_000L

    private val order =
        listOf(
            ChoiceKind.AllowOnce,
            ChoiceKind.RejectOnce,
            ChoiceKind.AllowAlways,
            ChoiceKind.RejectAlways,
            ChoiceKind.Other,
        )

    fun channel(context: Context) {
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(
                CHANNEL,
                context.getString(R.string.channel_approvals),
                NotificationManager.IMPORTANCE_HIGH,
            ).apply {
                description = context.getString(R.string.channel_approvals_description)
                lockscreenVisibility = android.app.Notification.VISIBILITY_PRIVATE
            },
        )
    }

    private fun id(requestId: String) = requestId.hashCode()

    private fun tag(host: String) = "$TAG:$host"

    /** Opens the app at the approval's session. */
    fun openSession(
        context: Context,
        host: String,
        session: String,
    ): PendingIntent? {
        val launch =
            context.packageManager.getLaunchIntentForPackage(context.packageName)?.apply {
                putExtra(EXTRA_HOST, host)
                putExtra(EXTRA_SESSION, session)
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
            } ?: return null
        return PendingIntent.getActivity(
            context,
            (host + session).hashCode(),
            launch,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
    }

    fun show(
        context: Context,
        approval: Approval,
    ) {
        val choices = approval.choices.sortedBy { order.indexOf(it.kind) }.take(MAX_ACTIONS)
        val builder =
            base(context, approval.host, approval.session)
                .setContentTitle(approval.title)
                .setContentText(approval.command ?: approval.summary)
                .setStyle(
                    NotificationCompat.BigTextStyle().bigText(
                        listOfNotNull(
                            approval.summary,
                            approval.command?.let { "$ $it" },
                            approval.cwd,
                        ).joinToString("\n"),
                    ),
                ).setCategory(NotificationCompat.CATEGORY_REMINDER)
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setTimeoutAfter((approval.expiresAtMs - System.currentTimeMillis()).coerceAtLeast(1000))
        for (choice in choices) {
            val decision =
                Decision(
                    host = approval.host,
                    session = approval.session,
                    requestId = approval.requestId,
                    fenceEpoch = approval.fenceEpoch,
                    choice = choice.id,
                    label = choice.label,
                    title = approval.title,
                    expiresAtMs = approval.expiresAtMs,
                )
            builder.addAction(0, choice.label, DecisionReceiver.intent(context, decision))
        }
        post(context, approval.host, approval.requestId, builder)
    }

    /** Takes down the notification of [requestId]: decided elsewhere, or gone. */
    fun withdraw(
        context: Context,
        host: String,
        requestId: String,
    ) = NotificationManagerCompat.from(context).cancel(tag(host), id(requestId))

    /** Shows that [decision] is being sent. */
    fun deciding(
        context: Context,
        decision: Decision,
    ) = post(
        context,
        decision.host,
        decision.requestId,
        base(context, decision.host, decision.session)
            .setContentTitle(decision.title)
            .setContentText(context.getString(R.string.approval_deciding, decision.label))
            .setOnlyAlertOnce(true)
            .setOngoing(true)
            .setProgress(0, 0, true)
            // Never past the request: by then it is answered, or expired.
            .setTimeoutAfter((decision.expiresAtMs - System.currentTimeMillis()).coerceAtLeast(1000)),
    )

    /** Shows how [decision] ended, briefly. */
    fun decided(
        context: Context,
        decision: Decision,
        outcome: String,
    ) = post(
        context,
        decision.host,
        decision.requestId,
        base(context, decision.host, decision.session)
            .setContentTitle(decision.title)
            .setContentText(outcome)
            .setOnlyAlertOnce(true)
            .setTimeoutAfter(OUTCOME_MS),
    )

    private fun base(
        context: Context,
        host: String,
        session: String,
    ) = NotificationCompat
        .Builder(context, CHANNEL)
        .setSmallIcon(R.drawable.ic_collie)
        .setSubText(host)
        .setAutoCancel(true)
        .setContentIntent(openSession(context, host, session))

    private fun post(
        context: Context,
        host: String,
        requestId: String,
        builder: NotificationCompat.Builder,
    ) {
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        channel(context)
        NotificationManagerCompat.from(context).notify(tag(host), id(requestId), builder.build())
    }

    /** Extras of the launch intent a notification opens. */
    const val EXTRA_HOST = "dev.wianger.collie.host"
    const val EXTRA_SESSION = "dev.wianger.collie.session"
}
