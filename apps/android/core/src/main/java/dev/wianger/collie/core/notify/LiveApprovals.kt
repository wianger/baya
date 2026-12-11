package dev.wianger.collie.core.notify

import android.content.Context
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.link.Presences
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Approvals notified on the lock screen while the app is away. They reach
 * the phone over its links, which stay up in the background; one decided
 * anywhere, or no longer waiting on its host, is taken down. A link that
 * drops and comes back changes nothing here: the core keeps a host's
 * approvals until the host says otherwise.
 */
internal object LiveApprovals {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val posted = Posted<Pair<String, String>>()

    fun start(
        app: Context,
        collie: Collie,
    ) {
        scope.launch {
            combine(collie.approvals, Presences.visible, ::Pair).collect { (approvals, visible) ->
                val pending = approvals.associateBy { it.host to it.requestId }
                val changes = posted.next(pending.keys.toList(), visible)
                for ((host, request) in changes.withdraw) ApprovalNotifications.withdraw(app, host, request)
                for (key in changes.show) ApprovalNotifications.show(app, pending.getValue(key))
            }
        }
    }

    /** A choice was tapped on [requestId]'s notification, which now shows how that goes. */
    fun taken(
        host: String,
        requestId: String,
    ) = posted.taken(host to requestId)
}
