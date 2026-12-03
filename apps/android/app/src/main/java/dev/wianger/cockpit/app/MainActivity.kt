package dev.wianger.cockpit.app

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import dev.wianger.cockpit.core.HostsController
import dev.wianger.cockpit.feature.hosts.HostsScreen

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) handle(intent)
        setContent {
            MaterialTheme {
                Surface { HostsScreen(HostsController.get()) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    /** `adb shell am start … --es host <address>` links to that host. */
    private fun handle(intent: Intent) {
        intent.getStringExtra(EXTRA_HOST)?.let { HostsController.get().connect(it) }
    }

    private companion object {
        const val EXTRA_HOST = "host"
    }
}
