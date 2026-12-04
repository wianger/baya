package dev.wianger.cockpit.core.push

import android.util.Log
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.toApproval
import dev.wianger.cockpit.ffi.PushException
import dev.wianger.cockpit.ffi.PushNotice

/** Opens each push with the phone's key: an approval to show, or one to take down. */
class PushService : FirebaseMessagingService() {
    override fun onMessageReceived(message: RemoteMessage) {
        val kid = message.data["kid"]
        val ct = message.data["ct"]
        if (kid == null || ct == null) {
            Log.w(TAG, "a push without kid and ct")
            return
        }
        val notice =
            try {
                Pushes.get(this).openPush(kid, ct)
            } catch (e: PushException) {
                Log.w(TAG, "a push did not open: ${e.message}")
                return
            }
        when (notice) {
            is PushNotice.Approval ->
                ApprovalNotifications.show(
                    this,
                    notice.approval.toApproval(),
                    notice.ttlSecs.toLong(),
                )
            is PushNotice.Cancel -> ApprovalNotifications.withdraw(this, notice.host, notice.requestId)
            PushNotice.Nothing -> {}
        }
    }

    override fun onRegistered(token: String) {
        // A core not running yet takes the kept token when it starts.
        Firebase.keep(this, token)
        Cockpit.running()?.setPushToken(token)
    }

    override fun onUnregistered(token: String) {
        Firebase.keep(this, null)
        Cockpit.running()?.setPushToken(null)
    }

    private companion object {
        const val TAG = "CockpitPush"
    }
}
