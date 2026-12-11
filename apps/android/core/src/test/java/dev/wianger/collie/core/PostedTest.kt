package dev.wianger.collie.core

import dev.wianger.collie.core.notify.Posted
import org.junit.Assert.assertEquals
import org.junit.Test

class PostedTest {
    private fun changes(
        show: List<String>,
        withdraw: List<String>,
    ) = Posted.Changes(show, withdraw)

    @Test
    fun aTappedChoiceIsNotPostedOverWhileItIsSent() {
        val posted = Posted<String>()
        assertEquals(changes(listOf("a"), emptyList()), posted.next(listOf("a"), visible = false))
        posted.taken("a")
        // Another approval arrives while a's decision is on its way.
        assertEquals(changes(listOf("b"), emptyList()), posted.next(listOf("a", "b"), visible = false))
        // a is decided: its notification shows the outcome, so it stays.
        assertEquals(changes(emptyList(), emptyList()), posted.next(listOf("b"), visible = false))
        // b is decided elsewhere: taken down.
        assertEquals(changes(emptyList(), listOf("b")), posted.next(emptyList(), visible = false))
    }

    @Test
    fun nothingIsPostedWhileTheAppIsOnScreen() {
        val posted = Posted<String>()
        assertEquals(changes(emptyList(), emptyList()), posted.next(listOf("a"), visible = true))
        assertEquals(changes(listOf("a"), emptyList()), posted.next(listOf("a"), visible = false))
        assertEquals(changes(emptyList(), emptyList()), posted.next(listOf("a"), visible = false))
    }
}
