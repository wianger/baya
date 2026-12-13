package dev.wianger.collie.feature.session

import dev.wianger.collie.core.Draft
import dev.wianger.collie.core.FileRef
import dev.wianger.collie.core.Mention

/**
 * One edit of a draft: the text from [fromStart] to [fromEnd] before it
 * is from [toStart] to [toEnd] after it.
 */
internal data class Change(
    val fromStart: Int,
    val fromEnd: Int,
    val toStart: Int,
    val toEnd: Int,
) {
    val delta: Int get() = (toEnd - toStart) - (fromEnd - fromStart)
}

/**
 * The mentions after an edit, and what more of the text goes with it: an
 * edit cutting a mention back from one edge takes the rest of it (deleted
 * whole, with a tick); any other edit inside one leaves its text as text.
 */
internal data class Tracked(
    val mentions: List<Mention>,
    /** To delete from the edited text, from start to end. */
    val swallow: Pair<Int, Int>?,
)

internal fun track(
    mentions: List<Mention>,
    changes: List<Change>,
    before: CharSequence,
    after: CharSequence,
): Tracked {
    if (changes.isEmpty()) return Tracked(mentions, null)
    var swallow: Pair<Int, Int>? = null
    val kept = mutableListOf<Mention>()
    for (m in mentions) {
        val shift = changes.filter { it.fromEnd <= m.start }.sumOf { it.delta }
        val touching = changes.filter { it.touches(m) }
        if (touching.isEmpty()) {
            kept += m.copy(start = m.start + shift, end = m.end + shift)
            continue
        }
        val cut = touching.singleOrNull()
        if (swallow == null && cut != null) {
            swallow = cut.cutBack(m, shift, before, after)
        }
    }
    val gone = swallow ?: return Tracked(kept, null)
    val length = gone.second - gone.first
    return Tracked(
        kept.map { if (it.start >= gone.second) it.copy(start = it.start - length, end = it.end - length) else it },
        gone,
    )
}

/** An edit inside [m], not merely beside it. */
private fun Change.touches(m: Mention) =
    if (fromStart == fromEnd) {
        fromStart > m.start && fromStart < m.end
    } else {
        fromStart < m.end && fromEnd > m.start
    }

/**
 * What else to delete when this edit only shortened [m] from one edge
 * (a backspace at its end, a forward delete at its start, or an IME
 * rewriting its word one letter shorter); `null` for any other edit.
 */
private fun Change.cutBack(
    m: Mention,
    shift: Int,
    before: CharSequence,
    after: CharSequence,
): Pair<Int, Int>? {
    val old = before.subSequence(fromStart, fromEnd)
    val new = after.subSequence(toStart, toEnd)
    if (new.length >= old.length) return null
    val start = m.start + shift
    // Cut from the end: what is left is the start of what was there.
    if (fromEnd == m.end && old.startsWith(new) && fromStart + new.length > m.start) {
        return start to toEnd
    }
    // Cut from the start: what is left is the end of what was there.
    if (fromStart == m.start && old.endsWith(new) && fromEnd - new.length < m.end) {
        return toStart to toStart + (m.end - fromEnd)
    }
    return null
}

/** What follows an `@` up to the cursor, while the user is picking a file. */
internal data class Query(
    /** Where the `@` is. */
    val at: Int,
    /** The cursor. */
    val end: Int,
    val text: String,
)

/** Before an `@` that starts a mention: what opens a phrase. */
private const val OPENERS = "([{<\"'“‘「『（【《"

/** The longest query looked back for. */
private const val LONGEST_QUERY = 256

/**
 * The query being typed at [cursor]: an `@` at the start, or after a space
 * or an opening mark (so `a@b.com` is never one), with no space since,
 * outside every mention.
 */
internal fun query(
    text: CharSequence,
    cursor: Int,
    mentions: List<Mention>,
): Query? {
    if (cursor !in 0..text.length || mentions.any { cursor > it.start && cursor <= it.end }) return null
    var i = cursor - 1
    while (i >= 0 && cursor - i <= LONGEST_QUERY) {
        val c = text[i]
        when {
            c.isWhitespace() -> return null
            c == '@' -> {
                val opens = i == 0 || text[i - 1].isWhitespace() || text[i - 1] in OPENERS
                return if (opens) Query(i, cursor, text.subSequence(i + 1, cursor).toString()) else null
            }
        }
        i--
    }
    return null
}

/**
 * [draft] with the query replaced by a mention of [file] shown as [shown],
 * a space after it unless one follows already, and where the cursor goes.
 */
internal fun pick(
    draft: Draft,
    query: Query,
    file: FileRef,
    shown: String,
): Pair<Draft, Int> {
    val rest = draft.text.substring(query.end)
    val space = if (rest.firstOrNull()?.isWhitespace() == true) "" else " "
    val inserted = shown + space
    val delta = inserted.length - (query.end - query.at)
    val mention = Mention(query.at, query.at + shown.length, file)
    val moved =
        draft.mentions.map {
            if (it.start >=
                query.end
            ) {
                it.copy(start = it.start + delta, end = it.end + delta)
            } else {
                it
            }
        }
    val text = draft.text.substring(0, query.at) + inserted + rest
    val cursor = query.at + shown.length + if (space.isEmpty()) 1 else space.length
    return Draft(text, (moved + mention).sortedBy { it.start }) to cursor
}

/**
 * [hits] narrowed to those whose path holds [query]'s letters in order
 * (ignoring case), each with where they matched: the client refining what
 * it has while the host's next answer is on its way.
 */
internal fun <T> refine(
    hits: List<T>,
    query: String,
    path: (T) -> String,
): List<Pair<T, List<Int>>> =
    hits.mapNotNull { hit ->
        val p = path(hit)
        var from = p.length
        val matched = ArrayList<Int>(query.length)
        // Matched from the end, so a name's letters win over its folders'.
        for (c in query.reversed()) {
            var i = from - 1
            while (i >= 0 && !p[i].equals(c, ignoreCase = true)) i--
            if (i < 0) return@mapNotNull null
            matched += i
            from = i
        }
        hit to matched.reversed()
    }
