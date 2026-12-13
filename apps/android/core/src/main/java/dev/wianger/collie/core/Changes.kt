package dev.wianger.collie.core

/** A page of what a session changed in its workspace since its base. */
data class Changes(
    val base: String,
    /** The state they were listed at: the next page and each file's patch name it. */
    val at: String,
    /** Every file's, not this page's only. */
    val totalFiles: Int,
    val added: Long,
    val removed: Long,
    val files: List<FileChange>,
    /** More files follow these. */
    val more: Boolean,
)

/** One file a session changed. */
data class FileChange(
    val path: String,
    /** Where it was renamed or copied from. */
    val from: String?,
    val kind: FileKind,
    /** What the path holds; a deleted one, what it held. */
    val entry: FileEntry,
    /** What it held before, when its mode or type changed. */
    val was: FileEntry?,
    /** Lines added and removed; null for a binary file or a submodule. */
    val added: Long?,
    val removed: Long?,
)

enum class FileKind { Added, Modified, Deleted, Renamed, Copied, TypeChanged }

/** What a path holds. */
enum class FileEntry { File, Executable, Symlink, Submodule }

/** One file's patch; [cut] when the host cut it short. */
data class Patch(
    val text: String,
    val cut: Boolean,
)
