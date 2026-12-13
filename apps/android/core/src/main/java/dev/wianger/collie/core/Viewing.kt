package dev.wianger.collie.core

import dev.wianger.collie.ffi.FileSourceArg
import dev.wianger.collie.ffi.FileView
import java.net.URI
import java.net.URISyntaxException
import dev.wianger.collie.ffi.FileContent as FfiContent

/** A file a viewer opens. */
sealed interface FileSource {
    /** The path shown for it. */
    val path: String

    /** Its last part. */
    val name: String get() = path.substringAfterLast('/').substringAfterLast('\\')

    /** [path] under [session]'s root [root]: 0 its workspace, then its other folders. */
    data class Workspace(
        val session: String,
        val root: Int,
        override val path: String,
    ) : FileSource

    /** Any path of the host. */
    data class Absolute(
        override val path: String,
    ) : FileSource

    /** [path] as it was in [at], a state of [session]'s reviewed changes. */
    data class Revision(
        val session: String,
        val at: String,
        override val path: String,
    ) : FileSource

    /** A copy a session's log carries, held by [Collie.capture] under [key]. */
    data class Captured(
        val key: String,
        override val path: String,
    ) : FileSource

    /** Image [key] that [terminal] drew, as the host has it. */
    data class TermImage(
        val terminal: Int,
        val key: String,
        override val path: String,
    ) : FileSource
}

/** A copy of a file as it went with a prompt, and the file it is of, if the host has it still. */
data class Captured(
    val name: String,
    val text: String,
    val current: FileSource?,
)

/** What a file read for a viewer holds. */
sealed interface FileContent {
    /** Lines [firstLine] on, [cut] short of the file's end. */
    data class Text(
        val text: String,
        val firstLine: Int,
        val cut: Boolean,
    ) : FileContent

    data class Image(
        val bytes: ByteArray,
        val mime: String,
    ) : FileContent {
        override fun equals(other: Any?) = other is Image && mime == other.mime && bytes.contentEquals(other.bytes)

        override fun hashCode() = 31 * bytes.contentHashCode() + mime.hashCode()
    }

    /** Not shown: only what it is. */
    data class Binary(
        val mime: String?,
    ) : FileContent
}

/** A file read for a viewer. */
data class FileRead(
    val content: FileContent,
    /** The whole file's bytes, when the host knows. */
    val size: Long?,
    /** It changed while read: what shows may mix two versions. */
    val changed: Boolean,
)

/**
 * The host path a `file:` URI names, as the host wrote it: `C:/x` for a Windows drive,
 * `\\server\share\x` for a share, `/x` otherwise; `null` for any other URI.
 */
fun pathOfFileUri(uri: String): String? {
    val parsed =
        try {
            URI(uri)
        } catch (_: URISyntaxException) {
            return null
        }
    if (!parsed.scheme.equals("file", ignoreCase = true)) return null
    val path = parsed.path ?: return null
    val authority = parsed.authority?.takeUnless { it.isEmpty() || it.equals("localhost", ignoreCase = true) }
    return when {
        authority != null -> "\\\\$authority${path.replace('/', '\\')}"
        Regex("^/[A-Za-z]:").containsMatchIn(path) -> path.substring(1)
        else -> path
    }
}

internal fun FileSource.toFfi(): FileSourceArg? =
    when (this) {
        is FileSource.Workspace -> FileSourceArg.Workspace(session, root.toUByte(), path)
        is FileSource.Absolute -> FileSourceArg.Absolute(path)
        is FileSource.Revision -> FileSourceArg.Revision(session, at, path)
        is FileSource.Captured, is FileSource.TermImage -> null
    }

internal fun FileView.toRead() =
    FileRead(
        when (val c = content) {
            is FfiContent.Text -> FileContent.Text(c.text, c.firstLine.toInt(), c.cut)
            is FfiContent.Image -> FileContent.Image(c.bytes, c.mime)
            is FfiContent.Binary -> FileContent.Binary(c.mime)
        },
        size?.toLong(),
        changed,
    )
