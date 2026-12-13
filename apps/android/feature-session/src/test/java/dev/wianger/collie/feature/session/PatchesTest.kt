package dev.wianger.collie.feature.session

import org.junit.Assert.assertEquals
import org.junit.Test

class PatchesTest {
    @Test
    fun aPatchShowsFromItsFirstHunk() {
        val patch =
            """
            diff --git a/a.txt b/a.txt
            index 1..2 100644
            --- a/a.txt
            +++ b/a.txt
            @@ -1 +1,2 @@
             one
            +two
            """.trimIndent() + "\n"
        assertEquals(listOf("@@ -1 +1,2 @@", " one", "+two"), hunks(patch))
    }

    @Test
    fun aPatchWithoutHunksShowsNoLines() {
        val binary =
            """
            diff --git a/b.bin b/b.bin
            new file mode 100644
            Binary files /dev/null and b/b.bin differ
            """.trimIndent()
        assertEquals(emptyList<String>(), hunks(binary))
        assertEquals(emptyList<String>(), hunks(""))
    }
}
