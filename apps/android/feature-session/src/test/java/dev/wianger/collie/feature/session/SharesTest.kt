package dev.wianger.collie.feature.session

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class SharesTest {
    @get:Rule val folder = TemporaryFolder()

    @Test
    fun eachShareKeepsItsOwnFileUnderAPlainName() {
        val root = folder.newFolder("shared")
        val first = writeShare(root, byteArrayOf(1), "a/b/../image.png")
        val second = writeShare(root, byteArrayOf(2), "image.png")
        assertNotEquals(first, second)
        assertEquals("image.png", first.name)
        assertArrayEquals(byteArrayOf(1), first.readBytes())
        assertArrayEquals(byteArrayOf(2), second.readBytes())
        assertEquals("image", writeShare(root, byteArrayOf(3), "..").name)
    }

    @Test
    fun sharesADayOldGoTheRestStay() {
        val root = folder.newFolder("shared")
        val old = writeShare(root, byteArrayOf(1), "old.png").parentFile!!
        val fresh = writeShare(root, byteArrayOf(2), "new.png").parentFile!!
        val now = 10 * 24 * 60 * 60 * 1000L
        old.setLastModified(now - 24 * 60 * 60 * 1000L)
        fresh.setLastModified(now - 60_000)
        sweepShares(root, now)
        assertFalse(old.exists())
        assertTrue(fresh.exists())
    }
}
