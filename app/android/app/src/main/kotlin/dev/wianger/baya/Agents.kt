package dev.wianger.baya

import android.Manifest
import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.provider.Settings
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/**
 * Agents at work in the notification shade and, on Android 16, as a Live
 * Update in the status bar. Dart decides what to show; this only shows it,
 * keeps the app running (and its connections up) while an agent works, and
 * hands taps back.
 */
object Agents {
    private const val LIVE_CHANNEL = "agents_live"
    private const val ALERT_CHANNEL = "agents_alerts"
    const val LIVE_ID = 1
    private const val ALERT_ID = 2
    private const val LIVE_TAG = "live"
    const val EXTRA_HOST = "dev.wianger.baya.host"
    const val EXTRA_SESSION = "dev.wianger.baya.session"
    const val EXTRA_PAYLOAD = "dev.wianger.baya.payload"
    const val EXTRA_TAG = "dev.wianger.baya.tag"
    const val REPLY = "dev.wianger.baya.reply"
    private const val ASKED = "asked_notifications"
    private const val ACCENT = 0xFFE0A93B.toInt()
    private const val WORKING_COLOR = 0xFF3B6FE8.toInt()
    private const val WAITING_COLOR = 0xFFF59E0B.toInt()
    private const val REMAINING_COLOR = 0xFF334155.toInt()

    private var channel: MethodChannel? = null

    /** What the live notification shows now; null when nothing is at work. */
    @Volatile
    var live: Map<*, *>? = null
        private set

    /** The service holds the live notification in the foreground. */
    @Volatile
    var serviceRunning = false

    /** The session a tapped notification opened the app on, until Dart asks. */
    private var launch: Map<String, String>? = null

    fun attach(activity: Activity, messenger: BinaryMessenger) {
        createChannels(activity)
        launch = sessionOf(activity.intent)
        val context = activity.applicationContext
        channel = MethodChannel(messenger, "dev.wianger.baya/agents").apply {
            setMethodCallHandler { call, result ->
                when (call.method) {
                    "live" -> showLive(context, call.arguments as? Map<*, *>)
                    "alert" -> (call.arguments as? Map<*, *>)?.let { alert(context, it) }
                    "cancel" -> (call.arguments as? String)?.let { cancel(context, it) }
                    "ask" -> ask(activity, call.argument<Boolean>("settings") == true)
                    "allowed" -> return@setMethodCallHandler result.success(
                        manager(context).areNotificationsEnabled()
                    )
                    "canPostPromoted" -> return@setMethodCallHandler result.success(
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) {
                            manager(context).canPostPromotedNotifications()
                        } else {
                            false
                        }
                    )
                    "openPromotedSettings" -> {
                        val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) {
                            Intent(Settings.ACTION_MANAGE_APP_PROMOTED_NOTIFICATIONS).apply {
                                data = Uri.fromParts("package", activity.packageName, null)
                            }
                        } else {
                            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
                                putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName)
                            }
                        }
                        try {
                            activity.startActivity(intent)
                        } catch (_: Exception) {
                            activity.startActivity(
                                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
                                    putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName)
                                }
                            )
                        }
                    }
                    "launch" -> {
                        val session = launch
                        launch = null
                        return@setMethodCallHandler result.success(session)
                    }
                    else -> return@setMethodCallHandler result.notImplemented()
                }
                result.success(null)
            }
        }
    }

    /** The app is closing for good: nothing is left to keep these current. */
    fun detach(context: Context) {
        channel?.setMethodCallHandler(null)
        channel = null
        showLive(context.applicationContext, null)
        manager(context).cancelAll()
    }

    /** A notification was tapped while the app was running. */
    fun opened(intent: Intent) {
        sessionOf(intent)?.let { channel?.invokeMethod("open", it) }
    }

    /** [text] is what was typed into a reply action. */
    fun action(payload: String, text: String? = null) {
        channel?.invokeMethod("action", mapOf("payload" to payload, "text" to text))
    }

    private fun sessionOf(intent: Intent?): Map<String, String>? {
        val host = intent?.getStringExtra(EXTRA_HOST) ?: return null
        val session = intent.getStringExtra(EXTRA_SESSION) ?: return null
        return mapOf("host" to host, "session" to session)
    }

    private fun manager(context: Context) =
        context.getSystemService(NotificationManager::class.java)

    private fun createChannels(context: Context) {
        manager(context).createNotificationChannels(
            listOf(
                NotificationChannel(
                    LIVE_CHANNEL,
                    context.getString(R.string.agents_live_channel),
                    NotificationManager.IMPORTANCE_DEFAULT,
                ).apply {
                    description = context.getString(R.string.agents_live_channel_about)
                    setSound(null, null)
                    enableVibration(false)
                    setShowBadge(false)
                },
                NotificationChannel(
                    ALERT_CHANNEL,
                    context.getString(R.string.agents_alert_channel),
                    NotificationManager.IMPORTANCE_HIGH,
                ).apply {
                    description = context.getString(R.string.agents_alert_channel_about)
                },
            )
        )
    }

    /** Asks for the notification permission; once, unless [settings]. */
    private fun ask(activity: Activity, settings: Boolean) {
        if (activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        ) {
            if (settings && !manager(activity).areNotificationsEnabled()) openSettings(activity)
            return
        }
        val prefs = activity.getSharedPreferences("baya", Context.MODE_PRIVATE)
        val asked = prefs.getBoolean(ASKED, false)
        if (!asked || activity.shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS)) {
            prefs.edit().putBoolean(ASKED, true).apply()
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 7)
        } else if (settings) {
            openSettings(activity)
        }
    }

    private fun openSettings(activity: Activity) {
        activity.startActivity(
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName)
        )
    }

    private fun showLive(context: Context, content: Map<*, *>?) {
        live = content
        if (content == null) {
            if (serviceRunning) {
                serviceRunning = false
                context.stopService(Intent(context, AgentService::class.java))
            }
            manager(context).cancel(LIVE_ID)
            return
        }
        if (serviceRunning) {
            manager(context).notify(LIVE_ID, buildLive(context, content))
            return
        }
        try {
            context.startForegroundService(Intent(context, AgentService::class.java))
        } catch (error: IllegalStateException) {
            // Not allowed from the background: show it all the same, without
            // keeping the app running.
            manager(context).notify(LIVE_ID, buildLive(context, content))
        }
    }

    fun buildLive(context: Context, content: Map<*, *>): Notification {
        val text = content["text"] as? String ?: ""
        val since = (content["since"] as? Number)?.toLong() ?: 0L
        val builder = Notification.Builder(context, LIVE_CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_baya)
            .setColor(ACCENT)
            .setContentTitle(content["title"] as? String ?: "")
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_PROGRESS)
            .setContentIntent(
                openIntent(context, content["host"] as? String, content["session"] as? String, LIVE_TAG)
            )
        if (since > 0) builder.setWhen(since).setShowWhen(true).setUsesChronometer(true)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) {
            // Android 16 Live Update: promoted ongoing pill in the status bar,
            // lock screen, and top of the notification shade using multi-segment
            // ProgressStyle + tracker icon + milestone checkpoint.
            builder.addExtras(Bundle().apply { putBoolean("android.requestPromotedOngoing", true) })
            builder.setColorized(false)
            (content["chip"] as? String)?.let { builder.setShortCriticalText(it) }
            val progress = (content["progress"] as? Number)?.toInt()
            val maxProgress = (content["maxProgress"] as? Number)?.toInt()
            val waiting = content["waiting"] == true
            val style = Notification.ProgressStyle()
                .setProgressTrackerIcon(Icon.createWithResource(context, R.drawable.ic_stat_baya))
            if (progress != null && maxProgress != null && maxProgress > 0) {
                val clamped = progress.coerceIn(0, maxProgress)
                val segColor = if (waiting) WAITING_COLOR else WORKING_COLOR
                val segments = mutableListOf<Notification.ProgressStyle.Segment>()
                if (clamped > 0) {
                    segments.add(Notification.ProgressStyle.Segment(clamped).setColor(segColor))
                }
                val rest = maxProgress - clamped
                if (rest > 0) {
                    segments.add(Notification.ProgressStyle.Segment(rest).setColor(REMAINING_COLOR))
                }
                if (segments.isEmpty()) {
                    segments.add(Notification.ProgressStyle.Segment(maxProgress).setColor(segColor))
                }
                style
                    .setStyledByProgress(true)
                    .setProgressSegments(segments)
                    .setProgress(clamped)
                if (waiting) {
                    style.setProgressPoints(
                        listOf(Notification.ProgressStyle.Point(clamped).setColor(WAITING_COLOR))
                    )
                }
            } else if (waiting) {
                style
                    .setStyledByProgress(true)
                    .setProgressSegments(
                        listOf(
                            Notification.ProgressStyle.Segment(50).setColor(WAITING_COLOR),
                            Notification.ProgressStyle.Segment(50).setColor(REMAINING_COLOR),
                        )
                    )
                    .setProgressPoints(
                        listOf(Notification.ProgressStyle.Point(50).setColor(WAITING_COLOR))
                    )
                    .setProgress(50)
            } else if (content["busy"] == true) {
                style.setProgressIndeterminate(true)
            }
            builder.setStyle(style)
        } else {
            builder.setStyle(Notification.BigTextStyle().bigText(text))
        }
        addActions(context, builder, content["actions"], LIVE_TAG)
        return builder.build()
    }

    private fun alert(context: Context, content: Map<*, *>) {
        val tag = content["id"] as? String ?: return
        val text = content["text"] as? String ?: ""
        val builder = Notification.Builder(context, ALERT_CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_baya)
            .setColor(ACCENT)
            .setContentTitle(content["title"] as? String ?: "")
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setAutoCancel(true)
            .setCategory(
                if (tag.startsWith("ask:")) Notification.CATEGORY_REMINDER
                else Notification.CATEGORY_STATUS
            )
            .setContentIntent(
                openIntent(context, content["host"] as? String, content["session"] as? String, tag)
            )
        (content["reply"] as? Map<*, *>)?.let { addReply(context, builder, it, tag) }
        addActions(context, builder, content["actions"], tag)
        manager(context).notify(tag, ALERT_ID, builder.build())
    }

    fun cancel(context: Context, tag: String) {
        if (tag == LIVE_TAG) return
        manager(context).cancel(tag, ALERT_ID)
    }

    private fun openIntent(context: Context, host: String?, session: String?, tag: String): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
            .setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .putExtra(EXTRA_HOST, host)
            .putExtra(EXTRA_SESSION, session)
        return PendingIntent.getActivity(
            context,
            tag.hashCode(),
            intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
    }

    /** A reply typed in the shade, as a messaging app's: the next prompt. */
    private fun addReply(context: Context, builder: Notification.Builder, reply: Map<*, *>, tag: String) {
        val label = reply["label"] as? String ?: return
        val input = RemoteInput.Builder(REPLY)
            .setLabel(reply["hint"] as? String ?: label)
            .build()
        val intent = Intent(context, AgentActionReceiver::class.java)
            .putExtra(EXTRA_PAYLOAD, reply["payload"] as? String)
            .putExtra(EXTRA_TAG, tag)
        // Mutable, so the system can add the typed text; explicit, as it must be.
        val pending = PendingIntent.getBroadcast(
            context,
            "$tag#reply".hashCode(),
            intent,
            PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        builder.addAction(
            Notification.Action.Builder(null as Icon?, label, pending)
                .addRemoteInput(input)
                .setSemanticAction(Notification.Action.SEMANTIC_ACTION_REPLY)
                .setAllowGeneratedReplies(false)
                .build()
        )
    }

    private fun addActions(context: Context, builder: Notification.Builder, raw: Any?, tag: String) {
        (raw as? List<*>)?.forEachIndexed { index, item ->
            val action = item as? Map<*, *> ?: return@forEachIndexed
            val intent = Intent(context, AgentActionReceiver::class.java)
                .putExtra(EXTRA_PAYLOAD, action["payload"] as? String)
                .putExtra(EXTRA_TAG, tag)
            val pending = PendingIntent.getBroadcast(
                context,
                "$tag#$index".hashCode(),
                intent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            builder.addAction(
                Notification.Action.Builder(null as Icon?, action["label"] as? String ?: "", pending).build()
            )
        }
    }
}

/** Keeps the app, and its connections to the computers, up while agents work. */
class AgentService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val content = Agents.live
        try {
            startForeground(
                Agents.LIVE_ID,
                Agents.buildLive(this, content ?: emptyMap<String, Any>()),
                // Messages from the agent on the computer, relayed here: the
                // type Android names for exactly this, no Play review needed.
                ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING,
            )
        } catch (error: RuntimeException) {
            stopSelf()
            return START_NOT_STICKY
        }
        Agents.serviceRunning = true
        // Everything finished before the service got going.
        if (content == null) {
            Agents.serviceRunning = false
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        Agents.serviceRunning = false
        super.onDestroy()
    }
}

/** A button on a notification: answered here, acted on by Dart. */
class AgentActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val payload = intent.getStringExtra(Agents.EXTRA_PAYLOAD) ?: return
        // Answered: the notification goes (a reply's would spin otherwise).
        intent.getStringExtra(Agents.EXTRA_TAG)?.let { Agents.cancel(context, it) }
        val text = RemoteInput.getResultsFromIntent(intent)
            ?.getCharSequence(Agents.REPLY)
            ?.toString()
            ?.trim()
        Agents.action(payload, text?.takeIf { it.isNotEmpty() })
    }
}
