package dev.wianger.cockpit.core

import android.content.Intent
import dev.wianger.cockpit.core.notify.ApprovalNotifications

/** Where a notification asks the app to open. */
data class Launch(
    val host: String,
    val session: String,
) {
    companion object {
        fun from(intent: Intent): Launch? {
            val host = intent.getStringExtra(ApprovalNotifications.EXTRA_HOST) ?: return null
            val session = intent.getStringExtra(ApprovalNotifications.EXTRA_SESSION) ?: return null
            return Launch(host, session)
        }
    }
}
