package dev.wianger.cockpit.core.notify

import android.content.Context
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import dev.wianger.cockpit.core.Boot
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Outcome
import dev.wianger.cockpit.core.R
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Sends a decision tapped on a notification through the process's core,
 * starting it if the process was not running. Waits a while for the link
 * to the host, and retries while there is none, until the request expires.
 */
class DecideWorker(
    context: Context,
    params: WorkerParameters,
) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val decision = Decision.from(inputData) ?: return Result.failure()
        val context = applicationContext
        if (System.currentTimeMillis() >= decision.expiresAtMs) {
            ApprovalNotifications.decided(context, decision, context.getString(R.string.approval_expired))
            return Result.failure()
        }
        val cockpit =
            when (val boot = Cockpit.boot(context)) {
                is Boot.Ready -> boot.cockpit
                is Boot.StaleHosts -> {
                    val why = context.getString(R.string.approval_stale_hosts)
                    ApprovalNotifications.decided(context, decision, context.getString(R.string.approval_failed, why))
                    return Result.failure()
                }
            }
        withTimeoutOrNull(LINK_WAIT_MS) {
            cockpit.hosts.first { state -> state.hosts.any { it.id == decision.host && it.linked } }
        } ?: return Result.retry()
        val outcome =
            when (
                val answer =
                    cockpit.resolve(
                        decision.host,
                        decision.session,
                        decision.requestId,
                        decision.fenceEpoch,
                        decision.choice,
                    )
            ) {
                Outcome.Stale -> context.getString(R.string.approval_stale)
                is Outcome.Refused -> context.getString(R.string.approval_failed, answer.reason)
                Outcome.Done, is Outcome.Created, is Outcome.Turn, is Outcome.Hits, is Outcome.Screen ->
                    context.getString(R.string.approval_sent, decision.label)
            }
        ApprovalNotifications.decided(context, decision, outcome)
        return Result.success()
    }

    private companion object {
        /** How long one attempt waits for the link to come up. */
        const val LINK_WAIT_MS = 20_000L
    }
}
