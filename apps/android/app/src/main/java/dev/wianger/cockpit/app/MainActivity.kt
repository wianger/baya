package dev.wianger.cockpit.app

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.feature.hosts.HostsScreen

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) handle(intent)
        setContent {
            MaterialTheme {
                Surface { HostsScreen(Cockpit.get(this)) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    /** `adb shell am start … --es host <address>` adds that host. */
    private fun handle(intent: Intent) {
        intent.getStringExtra(EXTRA_HOST)?.let { Cockpit.get(this).addHost(it) }
    }

    private companion object {
        const val EXTRA_HOST = "host"
    }
}
