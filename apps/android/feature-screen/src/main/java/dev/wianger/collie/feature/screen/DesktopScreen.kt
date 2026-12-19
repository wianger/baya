package dev.wianger.collie.feature.screen

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.view.SurfaceHolder
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutoutPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.describe
import dev.wianger.collie.moonlight.Moonlight
import dev.wianger.collie.moonlight.Refused
import kotlinx.coroutines.delay
import kotlin.time.Duration.Companion.seconds
import dev.wianger.collie.ui.R as Icons

/** The round trip past which the link to the host counts as slow. */
private const val SLOW_RTT_MS = 250

/** How long input that was not taken is said. */
private val REFUSED_SHOWN = 3.seconds

/**
 * [host]'s desktop on the whole screen, sideways: the host's main screen as
 * it is, at its own shape, streamed while this is shown.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun DesktopScreen(
    collie: Collie,
    host: String,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val activity = remember(context) { context.activity() }
    val model =
        viewModel(key = "desktop/$host") {
            DesktopModel(collie, Moonlight(context.applicationContext), host)
        }
    val state by model.state.collectAsStateWithLifecycle()
    val touch by model.touch.collectAsStateWithLifecycle()
    val muted by model.muted.collectAsStateWithLifecycle()
    val hosts by collie.hosts.collectAsStateWithLifecycle()
    val target = hosts.hosts.firstOrNull { it.id == host }
    val connection = (state as? Desktop.Streaming)?.connection

    DisposableEffect(activity) {
        val before = activity.requestedOrientation
        activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        val bars = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        bars.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        bars.hide(WindowInsetsCompat.Type.systemBars())
        onDispose {
            bars.show(WindowInsetsCompat.Type.systemBars())
            activity.requestedOrientation = before
        }
    }

    Box(Modifier.fillMaxSize().background(Color.Black)) {
        // Shown only sideways: a surface made upright would start a stream
        // only to stop it as the screen turns.
        if (LocalConfiguration.current.orientation != Configuration.ORIENTATION_LANDSCAPE) return@Box
        val (width, height) = remember(activity) { phoneSize(activity) }
        var view by remember { mutableStateOf<StreamView?>(null) }
        var zoomed by remember { mutableStateOf(false) }
        // What was last not taken, said for a moment.
        var refused by remember { mutableStateOf<Refused?>(null) }
        var refusals by remember { mutableIntStateOf(0) }
        LaunchedEffect(refusals) {
            delay(REFUSED_SHOWN)
            refused = null
        }
        // As the keyboard is, however it came or went.
        val typing = WindowInsets.isImeVisible
        AndroidView(
            factory = {
                StreamView(
                    it,
                    object : StreamView.Surfaces {
                        override fun created(
                            holder: SurfaceHolder,
                            fit: (Int, Int) -> Unit,
                        ) = model.created(holder, width, height, fit)

                        override fun destroyed(holder: SurfaceHolder) = model.destroyed(holder)
                    },
                ).also { created ->
                    created.onZoomed = { zoomed = it }
                    created.onRefused = {
                        refused = it
                        refusals++
                    }
                    view = created
                }
            },
            update = {
                it.connection = connection
                it.touchMode = touch
            },
            // The keyboard covers the desktop's bottom rather than shrinking all of it.
            modifier = Modifier.fillMaxSize(),
        )
        when (val shown = state) {
            Desktop.Waiting -> Progress(stringResource(R.string.desktop_starting))
            is Desktop.Working -> Progress(stringResource(shown.step.label()))
            is Desktop.Stopped ->
                Stopped(
                    shown.why.describe(),
                    retry = model::retry,
                    onBack = onBack,
                    pairAgain = model::pairAgain.takeIf { shown.why == Why.Unverified },
                )
            is Desktop.Refused ->
                Stopped(
                    shown.refused.describe(LocalResources.current),
                    retry = model::retry,
                    onBack = onBack,
                )
            Desktop.Relayed -> Stopped(stringResource(R.string.desktop_relayed), retry = model::retry, onBack = onBack)
            // Trying again cannot help: only a restart of the app.
            Desktop.Quarantined -> Stopped(stringResource(R.string.desktop_quarantined), retry = null, onBack = onBack)
            is Desktop.Streaming -> {
                val slow = shown.poor || (target?.rttMs ?: 0) > SLOW_RTT_MS
                Controls(
                    notice =
                        when {
                            refused == Refused.TOO_LONG -> stringResource(R.string.desktop_too_long)
                            refused == Refused.BACKED_UP -> stringResource(R.string.desktop_backed_up)
                            slow -> stringResource(R.string.desktop_slow)
                            else -> null
                        },
                    typing = typing,
                    // A host that takes no touches is only ever a trackpad.
                    touch = touch.takeIf { connection?.takesTouch == true },
                    onTouch = { model.setTouch(!touch) },
                    muted = muted,
                    onMute = { model.setMuted(!muted) },
                    zoomed = zoomed,
                    onUnzoom = { view?.unzoom() },
                    onKeyboard = { if (typing) view?.hideKeyboard() else view?.showKeyboard() },
                    onClose = onBack,
                )
            }
        }
    }
}

@Composable
private fun Why.describe(): String =
    when (this) {
        Why.Offline -> stringResource(R.string.desktop_offline)
        Why.Moved -> stringResource(R.string.desktop_moved)
        Why.NotPaired -> stringResource(R.string.desktop_not_paired)
        Why.Unverified -> stringResource(R.string.desktop_unverified)
        Why.Keystore -> stringResource(R.string.desktop_keystore)
        Why.Unreachable -> stringResource(R.string.desktop_unreachable)
        Why.TimedOut -> stringResource(R.string.desktop_timed_out)
        Why.Busy -> stringResource(R.string.desktop_busy)
        is Why.Ended -> stringResource(R.string.desktop_ended, detail)
        is Why.Failed -> stringResource(R.string.desktop_failed, detail)
    }

private fun Step.label() =
    when (this) {
        Step.Starting -> R.string.desktop_starting
        Step.Pairing -> R.string.desktop_pairing
        Step.Launching -> R.string.desktop_launching
        Step.Connecting -> R.string.desktop_connecting
    }

/**
 * The phone's panel held sideways, less the camera's cutout: what a stream
 * is shown on, in either sideways turn.
 */
private fun phoneSize(activity: Activity): Pair<Int, Int> {
    val metrics = activity.windowManager.maximumWindowMetrics
    val bounds = metrics.bounds
    val cut =
        metrics.windowInsets.getInsetsIgnoringVisibility(
            android.view.WindowInsets.Type
                .displayCutout(),
        )
    // On a short edge when sideways, however the phone holds it upright.
    val thickness = maxOf(cut.left, cut.top, cut.right, cut.bottom)
    return maxOf(bounds.width(), bounds.height()) - thickness to minOf(bounds.width(), bounds.height())
}

private tailrec fun Context.activity(): Activity =
    when (this) {
        is Activity -> this
        is ContextWrapper -> baseContext.activity()
        else -> error("the desktop is shown outside an activity")
    }

@Composable
private fun Progress(text: String) {
    Column(
        Modifier.fillMaxSize(),
        verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        CircularProgressIndicator(color = Color.White)
        Text(text, color = Color.White, style = MaterialTheme.typography.bodyLarge)
    }
}

@Composable
private fun Stopped(
    why: String,
    retry: (() -> Unit)?,
    onBack: () -> Unit,
    pairAgain: (() -> Unit)? = null,
) {
    Column(
        Modifier.fillMaxSize().displayCutoutPadding().padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            why.replaceFirstChar { it.uppercase() },
            color = Color.White,
            style = MaterialTheme.typography.bodyLarge,
            textAlign = TextAlign.Center,
            modifier = Modifier.widthIn(max = 560.dp),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(
                onClick = onBack,
                colors = ButtonDefaults.outlinedButtonColors(contentColor = Color.White),
            ) { Text(stringResource(R.string.desktop_back)) }
            if (pairAgain != null) {
                OutlinedButton(
                    onClick = pairAgain,
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = Color.White),
                ) { Text(stringResource(R.string.desktop_pair_again)) }
            }
            if (retry != null) Button(onClick = retry) { Text(stringResource(R.string.desktop_retry)) }
        }
    }
}

/** Out of the way in a corner: the keyboard, leaving, and a word when the network is poor. */
@Composable
private fun Controls(
    notice: String?,
    typing: Boolean,
    touch: Boolean?,
    onTouch: () -> Unit,
    muted: Boolean,
    onMute: () -> Unit,
    zoomed: Boolean,
    onUnzoom: () -> Unit,
    onKeyboard: () -> Unit,
    onClose: () -> Unit,
) {
    Row(
        Modifier.fillMaxSize().displayCutoutPadding().padding(8.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
        verticalAlignment = Alignment.Top,
    ) {
        notice?.let {
            Text(
                it,
                color = Color.White,
                style = MaterialTheme.typography.labelMedium,
                modifier =
                    Modifier
                        .background(Color(0x99000000), RoundedCornerShape(12.dp))
                        .padding(horizontal = 10.dp, vertical = 6.dp),
            )
        }
        Row(Modifier.background(Color(0x66000000), RoundedCornerShape(20.dp))) {
            // Shown only while zoomed: also says that it is.
            if (zoomed) {
                IconButton(onClick = onUnzoom) {
                    Icon(
                        painterResource(Icons.drawable.ic_shrink),
                        stringResource(R.string.desktop_unzoom),
                        tint = Color.White,
                    )
                }
            }
            if (touch != null) {
                // How the screen drives the desktop now; tapping switches.
                IconButton(onClick = onTouch) {
                    Icon(
                        painterResource(if (touch) Icons.drawable.ic_hand else Icons.drawable.ic_mouse_pointer),
                        stringResource(if (touch) R.string.desktop_to_trackpad else R.string.desktop_to_touch),
                        tint = Color.White,
                    )
                }
            }
            // The sound as it is now; tapping switches.
            IconButton(onClick = onMute) {
                Icon(
                    painterResource(if (muted) Icons.drawable.ic_volume_x else Icons.drawable.ic_volume_2),
                    stringResource(if (muted) R.string.desktop_unmute else R.string.desktop_mute),
                    tint = Color.White,
                )
            }
            IconButton(onClick = onKeyboard) {
                Icon(
                    painterResource(Icons.drawable.ic_keyboard),
                    stringResource(if (typing) R.string.desktop_keyboard_hide else R.string.desktop_keyboard_show),
                    tint = Color.White,
                )
            }
            IconButton(onClick = onClose) {
                Icon(painterResource(Icons.drawable.ic_x), stringResource(R.string.desktop_close), tint = Color.White)
            }
        }
    }
}
