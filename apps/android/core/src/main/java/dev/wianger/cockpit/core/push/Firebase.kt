package dev.wianger.cockpit.core.push

import android.content.Context
import android.util.Log
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import dev.wianger.cockpit.core.BuildConfig
import dev.wianger.cockpit.core.Cockpit

/**
 * FCM, configured at build time from the `cockpit.firebase.*` Gradle
 * properties rather than a google-services.json: a build without them
 * receives no pushes, and says so.
 */
internal object Firebase {
    private const val TAG = "CockpitPush"

    val configured: Boolean
        get() =
            listOf(
                BuildConfig.FIREBASE_PROJECT_ID,
                BuildConfig.FIREBASE_APP_ID,
                BuildConfig.FIREBASE_API_KEY,
                BuildConfig.FIREBASE_SENDER_ID,
            ).all { it.isNotEmpty() }

    /** Starts Firebase once; whether this build receives pushes. */
    fun start(context: Context): Boolean {
        if (!configured) return false
        if (FirebaseApp.getApps(context).isEmpty()) {
            FirebaseApp.initializeApp(
                context,
                FirebaseOptions
                    .Builder()
                    .setProjectId(BuildConfig.FIREBASE_PROJECT_ID)
                    .setApplicationId(BuildConfig.FIREBASE_APP_ID)
                    .setApiKey(BuildConfig.FIREBASE_API_KEY)
                    .setGcmSenderId(BuildConfig.FIREBASE_SENDER_ID)
                    .build(),
            )
        }
        return true
    }

    /**
     * Hands [cockpit] the token FCM last gave, and asks FCM to register: a
     * new token comes to [PushService.onRegistered].
     */
    fun followToken(
        context: Context,
        cockpit: Cockpit,
    ) {
        token(context)?.let(cockpit::setPushToken)
        FirebaseMessaging
            .getInstance()
            .register()
            .addOnFailureListener { Log.w(TAG, "FCM registration failed", it) }
    }

    private fun prefs(context: Context) = context.getSharedPreferences("push", Context.MODE_PRIVATE)

    fun token(context: Context): String? = prefs(context).getString(TOKEN, null)

    fun keep(
        context: Context,
        token: String?,
    ) = prefs(context).edit().putString(TOKEN, token).apply()

    private const val TOKEN = "fcm_token"
}
