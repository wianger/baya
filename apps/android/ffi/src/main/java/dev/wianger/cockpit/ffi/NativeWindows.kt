package dev.wianger.cockpit.ffi

import android.view.Surface

/**
 * Native windows for the terminal renderer. A `Surface` cannot cross UniFFI,
 * so its `ANativeWindow` is acquired here over JNI and handed on by ID.
 */
object NativeWindows {
    init {
        // The same library UniFFI loads through JNA; JNI needs it loaded too.
        System.loadLibrary("mobile_ffi")
    }

    /** [surface]'s window, held under an ID for `TerminalView.attachWindow`; 0 when it has none. */
    @JvmStatic
    external fun acquire(surface: Surface): Long

    /** Lets go of a window acquired and never attached. */
    @JvmStatic
    external fun release(id: Long)
}
