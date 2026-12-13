package dev.wianger.collie.core

import dev.wianger.collie.ffi.FileRefArg
import dev.wianger.collie.ffi.FilesView
import dev.wianger.collie.ffi.MentionArg

/** A file of the host as a session names it. */
sealed interface FileRef {
    /** How a prompt shows it. */
    val shown: String

    /** [path] under the session's root [root]: 0 its workspace, then its other folders. */
    data class Workspace(
        val root: Int,
        val path: String,
    ) : FileRef {
        override val shown get() = "@$path"
    }

    data class Absolute(
        val path: String,
    ) : FileRef {
        override val shown get() = "@$path"
    }
}

/** The draft's text from [start] to [end] (UTF-16, as the field counts) stands for [file]. */
data class Mention(
    val start: Int,
    val end: Int,
    val file: FileRef,
)

/** What the composer holds: text, and the mentions within it in order. */
data class Draft(
    val text: String,
    val mentions: List<Mention> = emptyList(),
) {
    val isBlank: Boolean get() = text.isBlank()

    /** This draft, then [after] below it, a blank line between. */
    operator fun plus(after: Draft): Draft {
        if (isBlank) return after
        if (after.isBlank) return this
        val shift = text.length + 2
        return Draft(
            "$text\n\n${after.text}",
            mentions + after.mentions.map { it.copy(start = it.start + shift, end = it.end + shift) },
        )
    }
}

/** What a picker's query found in a session. */
data class FilesFound(
    /** What names each root, the workspace first. */
    val roots: List<String>,
    val hits: List<FileHit>,
    /** Every root was listed whole. */
    val complete: Boolean,
)

data class FileHit(
    val root: Int,
    val path: String,
    val dir: Boolean,
    /** Which characters of [path] matched (UTF-16 indices). */
    val matched: List<Int>,
) {
    val name: String get() = path.substringAfterLast('/')
    val parent: String get() = path.substringBeforeLast('/', "")
}

internal fun FilesView.toFound() =
    FilesFound(
        roots = roots,
        hits = hits.map { FileHit(it.root.toInt(), it.path, it.dir, it.matched.map(UInt::toInt)) },
        complete = complete,
    )

internal fun Mention.toFfi() =
    MentionArg(
        start.toUInt(),
        end.toUInt(),
        when (val f = file) {
            is FileRef.Workspace -> FileRefArg.Workspace(f.root.toUByte(), f.path)
            is FileRef.Absolute -> FileRefArg.Absolute(f.path)
        },
    )
