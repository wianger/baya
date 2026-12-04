package dev.wianger.cockpit.core.link

import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.ServiceCompat

/**
 * A foreground service that does nothing but exist: while it runs,
 * Android neither freezes nor kills the process, and the core's links to
 * the hosts stay up. [Links] decides when.
 */
class LinkService : Service() {
    override fun onStartCommand(
        intent: Intent?,
        flags: Int,
        startId: Int,
    ): Int {
        // Android wants the notification now, even when the hold already ended.
        val hold = Links.started(this)
        if (hold != null) {
            ServiceCompat.startForeground(
                this,
                Links.NOTIFICATION,
                Links.notification(this, hold),
                // "Special use" came in Android 14; before it, a foreground service needs no type.
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                } else {
                    0
                },
            )
        }
        if (Links.current == null) stop()
        // A process that died took the core with it: nothing to restart for.
        return START_NOT_STICKY
    }

    /** Swiped out of recents: the person is done until they come back. */
    override fun onTaskRemoved(rootIntent: Intent?) = Links.dismiss()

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
