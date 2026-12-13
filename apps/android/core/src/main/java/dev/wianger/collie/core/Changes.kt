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

/** What discarding a worktree would lose, as it is now. */
data class AtRisk(
    /** Changed and untracked files; [paths] names the first of them. */
    val changed: Int,
    val paths: List<String>,
    /** Commits not in the branch it came from. */
    val unlanded: Int,
    /** Ignored files and directories; [ignoredPaths] names the first of them. */
    val ignored: Int,
    val ignoredPaths: List<String>,
    /** jj keeps the workspace's change, this one. */
    val kept: String?,
    /** What discarding accepts to discard just this. */
    val token: String,
) {
    val nothing: Boolean get() = changed == 0 && unlanded == 0 && ignored == 0
}

/** What landing a session's work did. */
data class Landing(
    val commit: String,
    /** The session's own branch it is on; jj's changes are on none. */
    val branch: String?,
    /** The branch it came from. */
    val into: String?,
    val integration: Integration,
    /** The work is in its branch: the session is closed, its worktree gone. */
    val closed: Boolean,
)

/** What became of bringing landed work into the branch it came from. */
sealed interface Integration {
    data object NotAsked : Integration

    /** The branch holds the work already. */
    data object Already : Integration

    data object FastForward : Integration

    data class Merged(
        val merge: String,
    ) : Integration

    /** The worktree came from a commit, or the branch is gone. */
    data object NoBranch : Integration

    /** The branch is checked out at [worktree], which Collie never changes. */
    data class CheckedOut(
        val worktree: String,
    ) : Integration

    data class Conflicts(
        val paths: List<String>,
    ) : Integration

    /** The branch moved meanwhile. */
    data object Moved : Integration

    /** A hook changed what was committed: not what was reviewed. */
    data object Altered : Integration
}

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
