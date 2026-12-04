package dev.wianger.cockpit.core.push

import android.content.Context
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.link.Presence
import dev.wianger.cockpit.core.link.Presences
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Approvals that reach the app over its own links, notified while the app
 * is away, as a push would: so a build without Firebase still asks on the
 * lock screen. A push for the same request replaces the notification
 * without alerting again; one decided anywhere is taken down.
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
            combine(cockpit.approvals, Presences.presence, ::Pair).collect { (approvals, presence) ->
                val pending = approvals.associateBy { it.host to it.requestId }
                synchronized(shown) {
                    for ((host, request) in shown - pending.keys) ApprovalNotifications.withdraw(app, host, request)
                    shown.retainAll(pending.keys)
                    if (presence !is Presence.Away) return@collect
                    val now = System.currentTimeMillis()
                    for ((key, approval) in pending) {
                        if (!shown.add(key)) continue
                        ApprovalNotifications.show(
                            app,
                            approval,
                            ((approval.expiresAtMs - now) / 1000).coerceAtLeast(1),
                        )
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
