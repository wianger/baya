package dev.wianger.collie.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ViewingTest {
    @Test
    fun file_uris_become_the_hosts_paths() {
        assertEquals("/home/a/b c#d.rs", pathOfFileUri("file:///home/a/b%20c%23d.rs"))
        assertEquals("C:/Users/a/x.rs", pathOfFileUri("file:///C:/Users/a/x.rs"))
        assertEquals("\\\\server\\share\\x.rs", pathOfFileUri("file://server/share/x.rs"))
        assertEquals("/x", pathOfFileUri("file://localhost/x"))
        assertNull(pathOfFileUri("https://example.com/x"))
        assertNull(pathOfFileUri("not a uri"))
    }
}
