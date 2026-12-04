package dev.wianger.cockpit.core.link

/** What the links are kept for, as the keeping notification says it. */
internal data class Hold(
    /** Hosts the person added, linked or not. */
    val hosts: Int,
    /** Turns running in live sessions. */
    val turns: Int,
    val approvals: Int,
)

/**
 * Whether to keep the links: always while there is a host to keep them
 * to, unless the person let go of them until they come back ([dismissed]).
 */
internal fun hold(
    going: Hold,
    dismissed: Boolean,
): Hold? = going.takeUnless { dismissed || it.hosts == 0 }
