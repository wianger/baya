package dev.wianger.cockpit.core.link

import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ProcessLifecycleOwner
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn

/** Whether any of the app's activities is on screen, and since when it is not. */
internal object Presences {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    val presence: StateFlow<Presence> by lazy {
        ProcessLifecycleOwner
            .get()
            .lifecycle.currentStateFlow
            .map { it.isAtLeast(Lifecycle.State.STARTED) }
            .distinctUntilChanged()
            .map { visible -> if (visible) Presence.Visible else Presence.Away(System.currentTimeMillis()) }
            .stateIn(scope, SharingStarted.Eagerly, Presence.Away(System.currentTimeMillis()))
    }
}
