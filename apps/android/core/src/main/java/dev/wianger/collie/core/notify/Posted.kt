package dev.wianger.collie.core.notify

/**
 * Which approvals have a notification of their own, and which a tapped
 * choice took over: that one now shows how the decision goes, and nothing
 * here posts over it or takes it down.
 */
internal class Posted<K> {
    private val shown = HashSet<K>()
    private val deciding = HashSet<K>()

    /** What to post and what to take down now that [pending] wait, in their order. */
    data class Changes<K>(
        val show: List<K>,
        val withdraw: List<K>,
    )

    @Synchronized
    fun next(
        pending: List<K>,
        visible: Boolean,
    ): Changes<K> {
        val keys = pending.toSet()
        val withdraw = shown.filter { it !in keys }
        shown.retainAll(keys)
        deciding.retainAll(keys)
        val show = if (visible) emptyList() else pending.filter { it !in deciding && shown.add(it) }
        return Changes(show, withdraw)
    }

    /** A choice was tapped on [key]'s notification. */
    @Synchronized
    fun taken(key: K) {
        shown.remove(key)
        deciding.add(key)
    }
}
