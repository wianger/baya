package dev.wianger.cockpit.core

import android.content.Context

/**
 * Hands the JVM and the application Context to the Rust core, which reads
 * the active network's DNS servers and interface details over JNI. UniFFI
 * loads the library through JNA, so JNI_OnLoad never runs; this explicit
 * call replaces it. Call once, before anything else touches the core.
 */
object AndroidContext {
    init {
        System.loadLibrary("mobile_ffi")
    }

    fun install(context: Context) = installNative(context.applicationContext)

    @JvmStatic
    private external fun installNative(context: Context)
}
