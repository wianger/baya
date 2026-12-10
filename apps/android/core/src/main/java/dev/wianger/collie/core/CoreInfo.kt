package dev.wianger.collie.core

import dev.wianger.collie.ffi.coreVersion

/** Build facts about the linked Rust core, for the diagnostics page. */
object CoreInfo {
    val version: String by lazy { coreVersion() }
}
