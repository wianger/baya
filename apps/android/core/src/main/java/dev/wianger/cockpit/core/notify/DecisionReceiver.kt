package dev.wianger.cockpit.core.notify

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.Data
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkManager
import java.util.concurrent.TimeUnit

/** A choice tapped on an approval's notification. */
internal data class Decision(
    val host: String,
    val session: String,
    val requestId: String,
    val fenceEpoch: Int,
    /** The choice's ID; `null` cancels the request. */
    val choice: String?,
    val label: String,
    val title: String,
    val expiresAtMs: Long,
) {
    fun toData(): Data =
        Data
            .Builder()
            .putString(HOST, host)
            .putString(SESSION, session)
            .putString(REQUEST, requestId)
            .putInt(FENCE, fenceEpoch)
            .putString(CHOICE, choice)
            .putString(LABEL, label)
            .putString(TITLE, title)
            .putLong(EXPIRES, expiresAtMs)
            .build()

    fun toIntent(intent: Intent): Intent =
        intent
            .putExtra(HOST, host)
            .putExtra(SESSION, session)
            .putExtra(REQUEST, requestId)
            .putExtra(FENCE, fenceEpoch)
            .putExtra(CHOICE, choice)
            .putExtra(LABEL, label)
            .putExtra(TITLE, title)
            .putExtra(EXPIRES, expiresAtMs)

    companion object {
        private const val HOST = "host"
        private const val SESSION = "session"
        private const val REQUEST = "request"
        private const val FENCE = "fence"
        private const val CHOICE = "choice"
        private const val LABEL = "label"
        private const val TITLE = "title"
        private const val EXPIRES = "expires"

        fun from(data: Data): Decision? =
            Decision(
                host = data.getString(HOST) ?: return null,
                session = data.getString(SESSION) ?: return null,
                requestId = data.getString(REQUEST) ?: return null,
                fenceEpoch = data.getInt(FENCE, -1).takeIf { it >= 0 } ?: return null,
                choice = data.getString(CHOICE),
                label = data.getString(LABEL).orEmpty(),
                title = data.getString(TITLE).orEmpty(),
                expiresAtMs = data.getLong(EXPIRES, 0),
            )

        fun from(intent: Intent): Decision? =
            Decision(
                host = intent.getStringExtra(HOST) ?: return null,
                session = intent.getStringExtra(SESSION) ?: return null,
                requestId = intent.getStringExtra(REQUEST) ?: return null,
                fenceEpoch = intent.getIntExtra(FENCE, -1).takeIf { it >= 0 } ?: return null,
                choice = intent.getStringExtra(CHOICE),
                label = intent.getStringExtra(LABEL).orEmpty(),
                title = intent.getStringExtra(TITLE).orEmpty(),
                expiresAtMs = intent.getLongExtra(EXPIRES, 0),
            )
    }
}

/**
 * Takes a tapped choice off the main thread at once: an expedited
 * [DecideWorker] sends it, and retries until the request expires.
 */
class DecisionReceiver : BroadcastReceiver() {
    override fun onReceive(
        context: Context,
        intent: Intent,
    ) {
        val decision = Decision.from(intent) ?: return
        LiveApprovals.taken(decision.host, decision.requestId)
        ApprovalNotifications.deciding(context, decision)
        val work =
            OneTimeWorkRequestBuilder<DecideWorker>()
                .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
                .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, RETRY_SECS, TimeUnit.SECONDS)
                .setInputData(decision.toData())
                .build()
        WorkManager
            .getInstance(context)
            .enqueueUniqueWork("decide:${decision.host}:${decision.requestId}", ExistingWorkPolicy.KEEP, work)
    }

    internal companion object {
        private const val RETRY_SECS = 10L

        fun intent(
            context: Context,
            decision: Decision,
        ): PendingIntent =
            PendingIntent.getBroadcast(
                context,
                (decision.requestId + decision.choice).hashCode(),
                decision.toIntent(Intent(context, DecisionReceiver::class.java)),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
    }
}
