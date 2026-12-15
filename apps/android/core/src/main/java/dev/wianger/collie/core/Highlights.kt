package dev.wianger.collie.core

import dev.wianger.collie.ffi.CodeClass
import dev.wianger.collie.ffi.highlightCode
import dev.wianger.collie.ffi.highlightFile

/** What kind of token a run of code is. */
enum class TokenKind {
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

/** A run of code of one kind, `start until end` in the string's own (UTF-16) indices. */
data class Token(
    val start: Int,
    val end: Int,
    val kind: TokenKind,
)

/** Syntax highlighting by the Rust core, the same tree-sitter grammars the desktop uses. */
object Highlights {
    /** Where code comes from, which says its language. */
    sealed interface Source {
        /** A Markdown fence, by its info string. */
        data class Fence(
            val info: String,
        ) : Source

        /** A file, by its name (a path may come before it). */
        data class File(
            val name: String,
        ) : Source
    }

    /**
     * The tokens of [code] in the language its [source] says, in order; none when the language is
     * unknown. Parses: call it off the main thread.
     */
    fun of(
        code: String,
        source: Source,
    ): List<Token> =
        when (source) {
            is Source.Fence -> highlightCode(code, source.info)
            is Source.File -> highlightFile(code, source.name)
        }.map { span ->
            Token(
                span.start.toInt(),
                span.end.toInt(),
                when (span.`class`) {
                    CodeClass.KEYWORD -> TokenKind.Keyword
                    CodeClass.STRING -> TokenKind.String
                    CodeClass.KEY -> TokenKind.Key
                    CodeClass.COMMENT -> TokenKind.Comment
                    CodeClass.FUNCTION -> TokenKind.Function
                    CodeClass.TYPE -> TokenKind.Type
                    CodeClass.CONSTANT -> TokenKind.Constant
                    CodeClass.PROPERTY -> TokenKind.Property
                    CodeClass.OPERATOR -> TokenKind.Operator
                    CodeClass.PUNCTUATION -> TokenKind.Punctuation
                    CodeClass.INSERTED -> TokenKind.Inserted
                    CodeClass.DELETED -> TokenKind.Deleted
                },
            )
        }
}
