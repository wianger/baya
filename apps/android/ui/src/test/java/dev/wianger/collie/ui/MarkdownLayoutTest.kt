package dev.wianger.collie.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.File

/** Every kind of block, laid out and drawn as the timeline would: in a column that scrolls. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [36], qualifiers = "w400dp-h2000dp-xxhdpi")
class MarkdownLayoutTest {
    @get:Rule
    val compose = createComposeRule()

    private val sample =
        """
        # Plan

        Some **bold**, `code`, ~~gone~~ and https://example.com/a; a [file](src/main.rs).

        ## Steps

        8. eight
        9. nine
        10. ten

        - [ ] open task
        - [x] done task

        > quoted
        > and more
        >
        > | in | quote |
        > |----|-------|
        > | a  | b     |

        | Left | Centre | Right with a long header that wraps |
        |:-----|:------:|------:|
        | a | b | c |
        | a much longer cell that should wrap inside its column | x | 42 |

        ```kotlin
        // the answer
        val x: Int = parse("42")
        ```
        """.trimIndent()

    /** Stands in for the Rust core: a few words, by kind. */
    private val wordHighlighter =
        CodeHighlighter { code: String, _: CodeSource ->
            listOf(
                "// the answer" to CodeKind.Comment,
                "val" to CodeKind.Keyword,
                "Int" to CodeKind.Type,
                "parse" to CodeKind.Function,
                "\"42\"" to CodeKind.String,
            ).mapNotNull { (word, kind) ->
                code.indexOf(word).takeIf { it >= 0 }?.let { CodeRun(it, it + word.length, kind) }
            }
        }

    @Test
    fun everyBlockLaysOutAndDraws() {
        var dark by mutableStateOf(false)
        compose.setContent {
            CollieTheme(dark = dark) {
                CompositionLocalProvider(LocalCodeHighlighter provides wordHighlighter) {
                    Surface {
                        Box(Modifier.width(400.dp).verticalScroll(rememberScrollState()).testTag("md")) {
                            Markdown(sample, Modifier.padding(16.dp), MaterialTheme.typography.bodyMedium)
                        }
                    }
                }
            }
        }
        for (shade in listOf(false, true)) {
            dark = shade
            compose.onNodeWithText("10.").assertIsDisplayed()
            compose.onNodeWithText("Right with a long header that wraps").assertIsDisplayed()
            val done = SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "Done")
            assertEquals(1, compose.onAllNodes(done).fetchSemanticsNodes().size)
            val image = compose.onNodeWithTag("md").captureToImage().asAndroidBitmap()
            assertTrue(image.height > 0)
            System.getProperty("collie.shots")?.let { dir ->
                File(dir, "markdown-${if (shade) "dark" else "light"}.png").outputStream().use {
                    image.compress(android.graphics.Bitmap.CompressFormat.PNG, 100, it)
                }
            }
        }
    }
}
