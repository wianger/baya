package dev.wianger.collie.core

/** The sessions of one directory an agent keeps, newest first. */
data class KeptIn(
    val cwd: String,
    val sessions: List<AgentSession>,
)

/**
 * [sessions] by directory, as importing shows them: each directory's newest
 * first and those with no date last; the directory last active first, and
 * those with no dated session last, in the order the agent gave them.
 */
fun byDirectory(sessions: List<AgentSession>): List<KeptIn> {
    val newestFirst = compareByDescending<AgentSession, Long?>(nullsFirst()) { it.updated }
    return sessions
        .groupBy { it.cwd }
        .map { (cwd, kept) -> KeptIn(cwd, kept.sortedWith(newestFirst)) }
        .sortedWith(compareByDescending<KeptIn, Long?>(nullsFirst()) { group -> group.sessions.first().updated })
}
