package dev.wianger.cockpit.core.push

import android.content.Context
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import dev.wianger.cockpit.core.R
import dev.wianger.cockpit.ffi.Answer
import dev.wianger.cockpit.ffi.PushException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Sends a decision from the lock screen through [dev.wianger.cockpit.ffi.PushCore]:
 * the running core's link, or one of its own. Retries while the host
 * cannot be reached, until the request expires.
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
        val answer =
            try {
                withContext(Dispatchers.IO) {
                    Pushes
                        .get(context)
                        .resolveApproval(
                            decision.host,
                            decision.session,
                            decision.requestId,
                            decision.fenceEpoch.toUInt(),
                            decision.choice,
                        )
                }
            } catch (e: PushException.Unreachable) {
                Log.i(TAG, "the host cannot be reached yet: ${e.reason}")
                return Result.retry()
            } catch (e: PushException) {
                ApprovalNotifications.decided(context, decision, context.getString(R.string.approval_failed, e.message))
                return Result.failure()
            }
        val outcome =
            when (answer) {
                Answer.Done -> context.getString(R.string.approval_sent, decision.label)
                Answer.Stale -> context.getString(R.string.approval_stale)
                is Answer.Refused -> context.getString(R.string.approval_failed, answer.reason)
                is Answer.Created, is Answer.Turn, is Answer.Hits ->
                    context.getString(
                        R.string.approval_sent,
                        decision.label,
                    )
            }
        ApprovalNotifications.decided(context, decision, outcome)
        return Result.success()
    }

    private companion object {
        const val TAG = "CockpitDecide"
    }
}
