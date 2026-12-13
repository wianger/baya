package dev.wianger.collie.feature.session

import androidx.compose.material3.ColorScheme
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import dev.wianger.collie.ui.CollieColors

/** [lines] of a patch as one text, each line in its colour: added, removed, hunks; file headers quiet. */
internal fun patchText(
    lines: List<String>,
    colors: CollieColors,
    scheme: ColorScheme,
): AnnotatedString =
    buildAnnotatedString {
        lines.forEachIndexed { n, line ->
            if (n > 0) append('\n')
            val color =
                when {
                    line.startsWith("+++") || line.startsWith("---") -> scheme.onSurfaceVariant
                    line.startsWith("+") -> colors.added
                    line.startsWith("-") -> colors.removed
                    line.startsWith("@@") -> scheme.primary
                    else -> Color.Unspecified
                }
            withStyle(SpanStyle(color = color)) { append(line) }
        }
    }

/** A file's patch without its header, which the file's row says: from its first hunk on. */
internal fun hunks(patch: String): List<String> {
    val lines = patch.trimEnd('\n').lines()
    val first = lines.indexOfFirst { it.startsWith("@@") }
    return if (first < 0) emptyList() else lines.drop(first)
}
