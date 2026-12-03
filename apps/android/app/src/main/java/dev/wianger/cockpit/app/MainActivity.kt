package dev.wianger.cockpit.app

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import dev.wianger.cockpit.core.SpikeController
import dev.wianger.cockpit.feature.trust.SpikeScreen

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val controller = SpikeController.get(this)
        if (savedInstanceState == null) handle(intent, controller)
        setContent {
            MaterialTheme {
                Surface { SpikeScreen(controller) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent, SpikeController.get(this))
    }

    /** `adb shell am start … --es ticket cockpit-enroll:…` enrolls, then connects. */
    private fun handle(
        intent: Intent,
        controller: SpikeController,
    ) {
        intent.getStringExtra(EXTRA_TICKET)?.let { controller.enroll(it, thenConnect = true) }
        if (intent.getBooleanExtra(EXTRA_CONNECT, false)) controller.connect()
    }

    private companion object {
        const val EXTRA_TICKET = "ticket"
        const val EXTRA_CONNECT = "connect"
    }
}
