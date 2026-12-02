package dev.wianger.cockpit.core

import dev.wianger.cockpit.ffi.coreVersion

/** Build facts about the linked Rust core, for the diagnostics page. */
object CoreInfo {
    val version: String by lazy { coreVersion() }
}
