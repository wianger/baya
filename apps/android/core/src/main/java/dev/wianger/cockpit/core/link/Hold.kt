package dev.wianger.cockpit.core.link

/** What the app has going that a link to the hosts serves. */
internal data class Activity(
    /** Hosts the person added, linked or not. */
    val hosts: Int,
    /** Turns running in live sessions. */
    val turns: Int,
    val approvals: Int,
    /** Sessions and terminals on screen, or left on screen when the app went away. */
    val sessions: Int,
    val terminals: Int,
)

/** Where the app is: on screen, or away since a moment. */
internal sealed interface Presence {
    data object Visible : Presence

    data class Away(
        val sinceMs: Long,
    ) : Presence
}

/** Why the links are kept open, as the keeping notification says it. */
internal sealed interface Hold {
    val hosts: Int

    /** Work under way: kept for as long as it lasts. */
    data class Busy(
        override val hosts: Int,
        val turns: Int,
        val approvals: Int,
    ) : Hold

    /** Something open to come back to: kept until [untilMs] once the app is away. */
    data class Viewing(
        override val hosts: Int,
        val sessions: Int,
        val terminals: Int,
        /** `null` while the app is on screen. */
        val untilMs: Long?,
    ) : Hold
}

/** How long links stay up for an open session or terminal after the app goes away. */
internal const val VIEWING_GRACE_MS = 30 * 60 * 1000L

/**
 * Whether to keep the links open, and why. [dismissed] is the person
 * saying no until they come back. Nothing is kept without a host.
 */
internal fun hold(
    activity: Activity,
    presence: Presence,
    dismissed: Boolean,
    nowMs: Long,
): Hold? {
    if (dismissed || activity.hosts == 0) return null
    if (activity.turns > 0 || activity.approvals > 0) {
        return Hold.Busy(activity.hosts, activity.turns, activity.approvals)
    }
    if (activity.sessions == 0 && activity.terminals == 0) return null
    return when (presence) {
        Presence.Visible -> Hold.Viewing(activity.hosts, activity.sessions, activity.terminals, untilMs = null)
        is Presence.Away -> {
            val until = presence.sinceMs + VIEWING_GRACE_MS
            if (nowMs < until) Hold.Viewing(activity.hosts, activity.sessions, activity.terminals, until) else null
        }
    }
}
