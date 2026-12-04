package dev.wianger.cockpit.core.notify

import android.content.Context
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.link.Presences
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

    /** Notified from here and not yet decided from the notification. */
    private val shown = HashSet<Pair<String, String>>()

    fun start(
        app: Context,
        cockpit: Cockpit,
    ) {
        scope.launch {
            combine(cockpit.approvals, Presences.visible, ::Pair).collect { (approvals, visible) ->
                val pending = approvals.associateBy { it.host to it.requestId }
                synchronized(shown) {
                    for ((host, request) in shown - pending.keys) ApprovalNotifications.withdraw(app, host, request)
                    shown.retainAll(pending.keys)
                    if (visible) return@collect
                    for ((key, approval) in pending) {
                        if (shown.add(key)) ApprovalNotifications.show(app, approval)
                    }
                }
            }
        }
    }

    /** A choice was tapped on [requestId]'s notification, which now shows how that goes. */
    fun taken(
        host: String,
        requestId: String,
    ) {
        synchronized(shown) { shown.remove(host to requestId) }
    }
}
