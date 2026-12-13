package dev.wianger.collie.feature.session

import dev.wianger.collie.core.Draft
import dev.wianger.collie.core.FileRef
import dev.wianger.collie.core.Mention
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DraftingTest {
    private val lib = FileRef.Workspace(0, "src/lib.rs")

    /** "see @src/lib.rs now": the mention is 4 until 15. */
    private val text = "see @src/lib.rs now"
    private val mention = Mention(4, 15, lib)

    private fun edit(
        start: Int,
        end: Int,
        with: String,
    ): Tracked {
        val after = text.substring(0, start) + with + text.substring(end)
        return track(listOf(mention), listOf(Change(start, end, start, start + with.length)), text, after)
    }

    @Test
    fun typing_beside_a_mention_moves_it() {
        assertEquals(listOf(Mention(5, 16, lib)), edit(0, 0, "I").mentions)
        assertEquals(listOf(mention), edit(15, 15, "!").mentions)
        assertEquals(listOf(Mention(6, 17, lib)), edit(4, 4, "an").mentions)
    }

    @Test
    fun a_backspace_at_its_end_takes_it_whole() {
        val tracked = edit(14, 15, "")
        assertEquals(emptyList<Mention>(), tracked.mentions)
        assertEquals(4 to 14, tracked.swallow)
    }

    @Test
    fun an_ime_rewriting_it_one_letter_shorter_takes_it_whole() {
        val tracked = edit(4, 15, "@src/lib.r")
        assertEquals(emptyList<Mention>(), tracked.mentions)
        assertEquals(4 to 14, tracked.swallow)
    }

    @Test
    fun a_forward_delete_at_its_start_takes_it_whole() {
        assertEquals(4 to 14, edit(4, 5, "").swallow)
    }

    @Test
    fun an_edit_inside_leaves_its_text_as_text() {
        val tracked = edit(8, 8, "x")
        assertEquals(emptyList<Mention>(), tracked.mentions)
        assertNull(tracked.swallow)
        assertNull(edit(8, 9, "").swallow)
    }

    @Test
    fun what_is_swallowed_moves_the_mentions_after_it() {
        val other = Mention(20, 25, FileRef.Workspace(0, "a.rs"))
        val before = "$text @a.rs"
        val after = before.removeRange(14, 15)
        val tracked = track(listOf(mention, other), listOf(Change(14, 15, 14, 14)), before, after)
        assertEquals(listOf(Mention(9, 14, other.file)), tracked.mentions)
    }

    @Test
    fun an_at_starts_a_query_only_where_a_word_starts() {
        assertEquals(Query(0, 3, "sr"), query("@sr", 3, emptyList()))
        assertEquals(Query(4, 7, "li"), query("see @li", 7, emptyList()))
        assertEquals(Query(1, 3, "x"), query("(@x", 3, emptyList()))
        assertEquals(Query(1, 2, ""), query("「@", 2, emptyList()))
        assertNull(query("a@b.com", 7, emptyList()))
        assertNull(query("@src lib", 8, emptyList()))
        assertNull(query(text, 15, listOf(mention)))
        assertNull(query(text, 10, listOf(mention)))
    }

    @Test
    fun a_pick_replaces_the_query_and_moves_what_follows() {
        val later = Mention(9, 14, FileRef.Workspace(0, "b.rs"))
        val draft = Draft("see @li. @b.rs", listOf(later))
        val (picked, cursor) = pick(draft, Query(4, 7, "li"), lib, "@src/lib.rs")
        assertEquals("see @src/lib.rs . @b.rs", picked.text)
        assertEquals(listOf(Mention(4, 15, lib), Mention(18, 23, later.file)), picked.mentions)
        assertEquals(16, cursor)
        val (spaced, after) = pick(Draft("@l x"), Query(0, 2, "l"), lib, "@src/lib.rs")
        assertEquals("@src/lib.rs x", spaced.text)
        assertEquals(12, after)
    }

    @Test
    fun refining_keeps_what_still_matches_with_its_letters() {
        val hits = listOf("src/lib.rs", "src/main.rs", "README.md")
        val refined = refine(hits, "lr", { it })
        assertEquals(listOf("src/lib.rs" to listOf(4, 8)), refined)
        assertEquals(hits, refine(hits, "", { it }).map { it.first })
    }
}
