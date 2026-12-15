package dev.wianger.collie.ui

import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.font.FontStyle

/** What kind of token a run of code is, for colouring. */
enum class CodeKind {
    Keyword,
    String,
    Key,
    Comment,
    Function,
    Type,
    Constant,
    Property,
    Operator,
    Punctuation,
    Inserted,
    Deleted,
}

/** A run of code of one kind: `start until end` in the code's indices. */
@Immutable
data class CodeRun(
    val start: Int,
    val end: Int,
    val kind: CodeKind,
)

/** Where code comes from, which says its language. */
sealed interface CodeSource {
    /** A Markdown fence, by its info string. */
    data class Fence(
        val info: String,
    ) : CodeSource

    /** A file, by its name (a path may come before it). */
    data class File(
        val name: String,
    ) : CodeSource
}

/** Finds the runs of code in a language; slow work, called off the main thread. */
fun interface CodeHighlighter {
    fun runs(
        code: String,
        source: CodeSource,
    ): List<CodeRun>
}

/** The app's highlighter; without one, code shows plain. */
val LocalCodeHighlighter = staticCompositionLocalOf<CodeHighlighter?> { null }

/** A colour for each kind of token, from the theme's ink: quiet, one family per kind. */
@Immutable
data class CodeColors(
    val keyword: Color,
    val string: Color,
    val name: Color,
    val comment: Color,
    val type: Color,
    val constant: Color,
    val property: Color,
    val punctuation: Color,
    /** A diff's added and removed lines: the theme's own added and removed. */
    val inserted: Color,
    val deleted: Color,
) {
    fun style(kind: CodeKind): SpanStyle =
        when (kind) {
            CodeKind.Keyword -> SpanStyle(color = keyword)
            CodeKind.String -> SpanStyle(color = string)
            CodeKind.Key, CodeKind.Function -> SpanStyle(color = name)
            CodeKind.Comment -> SpanStyle(color = comment, fontStyle = FontStyle.Italic)
            CodeKind.Type -> SpanStyle(color = type)
            CodeKind.Constant -> SpanStyle(color = constant)
            CodeKind.Property -> SpanStyle(color = property)
            CodeKind.Operator, CodeKind.Punctuation -> SpanStyle(color = punctuation)
            CodeKind.Inserted -> SpanStyle(color = inserted)
            CodeKind.Deleted -> SpanStyle(color = deleted)
        }
}

internal val LightCode =
    CodeColors(
        keyword = Color(0xFF7A3E8F),
        string = Color(0xFF3F6B2E),
        name = Color(0xFF2F5A86),
        comment = Color(0xFF706B61),
        type = Color(0xFF8C5A12),
        constant = Color(0xFFA0442C),
        property = Color(0xFF8A4560),
        punctuation = Color(0xFF6A665E),
        inserted = Color(0xFF2E6B3F),
        deleted = Color(0xFFA33A2E),
    )

internal val DarkCode =
    CodeColors(
        keyword = Color(0xFFC9A3DB),
        string = Color(0xFFA3C98F),
        name = Color(0xFF93B6DD),
        comment = Color(0xFF8C887F),
        type = Color(0xFFE2BC78),
        constant = Color(0xFFE9A184),
        property = Color(0xFFDDA6BC),
        punctuation = Color(0xFFA9A59C),
        inserted = Color(0xFF8FCB9F),
        deleted = Color(0xFFF0A196),
    )

/** [code] with each run in its colour; runs past the end (from older code) are left out. */
fun highlighted(
    code: String,
    runs: List<CodeRun>,
    colors: CodeColors,
): AnnotatedString {
    val builder = AnnotatedString.Builder(code)
    for (run in runs) {
        if (run.start < run.end && run.end <= code.length) builder.addStyle(colors.style(run.kind), run.start, run.end)
    }
    return builder.toAnnotatedString()
}
