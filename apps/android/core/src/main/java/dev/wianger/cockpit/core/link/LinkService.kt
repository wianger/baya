package dev.wianger.cockpit.core.link

import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.ServiceCompat
import dev.wianger.cockpit.core.Boot
import dev.wianger.cockpit.core.Cockpit

/**
 * A foreground service that does nothing but exist: while it runs,
 * Android neither freezes nor kills the process, and the core's links to
 * the hosts stay up. [Links] decides when. Should Android end the process
 * anyway, it starts the service again, and the service starts the core.
 */
class LinkService : Service() {
    override fun onStartCommand(
        intent: Intent?,
        flags: Int,
        startId: Int,
    ): Int {
        Links.started(this)
        // Android wants the notification now, before anything is known.
        ServiceCompat.startForeground(
            this,
            Links.NOTIFICATION,
            Links.notification(this, Links.current),
            // "Special use" came in Android 14; before it, a foreground service needs no type.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            } else {
                0
            },
        )
        // Started again by Android, or after a reboot: the core starts
        // here, and [Links] hears from it which hosts there are.
        if (Cockpit.boot(this) is Boot.StaleHosts) {
            // Only the app gets past hosts another build stored.
            Links.unwanted(this)
            stop()
            return START_NOT_STICKY
        }
        if (Links.settled && Links.current == null) stop()
        return START_STICKY
    }

    fun stop() {
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        Links.stopped(this)
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
