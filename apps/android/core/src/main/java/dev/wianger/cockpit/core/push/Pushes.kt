package dev.wianger.cockpit.core.push

import android.content.Context
import dev.wianger.cockpit.ffi.PushCore

/** The process's [PushCore], opened on first use; it needs no running core. */
internal object Pushes {
    @Volatile
    private var instance: PushCore? = null

    fun get(context: Context): PushCore =
        instance ?: synchronized(this) {
            instance ?: PushCore.open(context.applicationContext.filesDir.absolutePath).also { instance = it }
        }
}
