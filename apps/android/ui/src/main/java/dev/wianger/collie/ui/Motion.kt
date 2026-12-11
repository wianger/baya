package dev.wianger.collie.ui

import android.database.ContentObserver
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp

/**
 * Collie's motion, in one place so every screen moves alike. Whatever moves
 * through space springs, so it can be turned mid-flight; opacity and color
 * fade on a clock.
 */
object CollieMotion {
    private const val SNAPPY_DAMPING = 0.84f
    private const val SNAPPY_STIFFNESS = 580f
    private const val STANDARD_DAMPING = 0.86f
    private const val STANDARD_STIFFNESS = 380f
    private const val GENTLE_DAMPING = 0.90f
    private const val GENTLE_STIFFNESS = 260f

    /** Small things: a chevron, a pill, a press. */
    fun <T> snappy() = spring<T>(SNAPPY_DAMPING, SNAPPY_STIFFNESS)

    /** Layout: a dock opening, a run folding, an entry arriving. */
    fun <T> standard() = spring<T>(STANDARD_DAMPING, STANDARD_STIFFNESS)

    /** Calm moves: rows settling into a new order. */
    fun <T> gentle() = spring<T>(GENTLE_DAMPING, GENTLE_STIFFNESS)

    val StandardSize = standard<IntSize>()
    val StandardOffset = standard<IntOffset>()
    val GentleOffset = gentle<IntOffset>()
    val SnappyFloat = snappy<Float>()

    const val FADE_FAST_MS = 120
    const val FADE_STANDARD_MS = 180

    /** How long "done" stays in sight before it folds away. */
    const val DWELL_CONFIRM_MS = 420L

    /** How long "copied" stays in sight. */
    const val DWELL_COPIED_MS = 1400L

    const val SHIMMER_MS = 1350
    const val BREATH_MS = 1100
    const val DOTS_MS = 600
}

internal val LocalReducedMotion = staticCompositionLocalOf { false }

/** Whether the user turned animations off; looping motion then stays still. */
@Composable
fun reducedMotion(): Boolean = LocalReducedMotion.current

/** Android's animator scale, read once and followed live by one observer for the whole app. */
@Composable
internal fun observeReducedMotion(): Boolean {
    val resolver = LocalContext.current.contentResolver

    fun read() = Settings.Global.getFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f
    val reduced = remember(resolver) { mutableStateOf(read()) }
    DisposableEffect(resolver) {
        val observer =
            object : ContentObserver(Handler(Looper.getMainLooper())) {
                override fun onChange(selfChange: Boolean) {
                    reduced.value = read()
                }
            }
        resolver.registerContentObserver(
            Settings.Global.getUriFor(Settings.Global.ANIMATOR_DURATION_SCALE),
            false,
            observer,
        )
        onDispose { resolver.unregisterContentObserver(observer) }
    }
    return reduced.value
}

/**
 * [content] with a highlight sweeping across it while [active]: work in
 * progress. Only the drawing changes, never the layout.
 */
@Composable
fun Shimmer(
    active: Boolean,
    modifier: Modifier = Modifier,
    /** What sweeps across; by default, whatever stands out from the page's ink. */
    glint: Color? = null,
    content: @Composable () -> Unit,
) {
    if (!active || reducedMotion()) {
        Box(modifier) { content() }
        return
    }
    val phase by rememberInfiniteTransition("shimmer").animateFloat(
        0f,
        1f,
        infiniteRepeatable(tween(CollieMotion.SHIMMER_MS, easing = LinearEasing)),
        label = "phase",
    )
    // A glint brighter than the ink it crosses: the page in the light, the ink itself in the dark.
    val surface = MaterialTheme.colorScheme.surface
    val sweep = glint ?: if (surface.luminance() > 0.5f) surface else MaterialTheme.colorScheme.onSurface
    Box(
        modifier
            .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }
            .drawWithContent {
                drawContent()
                val band = maxOf(size.width * 0.35f, 48.dp.toPx())
                val x = -band + (size.width + 2 * band) * phase
                drawRect(
                    Brush.linearGradient(
                        listOf(Color.Transparent, sweep.copy(alpha = 0.75f), Color.Transparent),
                        start = Offset(x - band, 0f),
                        end = Offset(x + band, 0f),
                    ),
                    blendMode = BlendMode.SrcAtop,
                )
            },
    ) { content() }
}

/** A status dot that breathes while something runs. */
@Composable
fun BreathingDot(
    color: Color,
    modifier: Modifier = Modifier,
    size: Dp = 8.dp,
) {
    if (reducedMotion()) {
        StatusDot(color, modifier, size)
        return
    }
    val breath by rememberInfiniteTransition("breath").animateFloat(
        0f,
        1f,
        infiniteRepeatable(tween(CollieMotion.BREATH_MS, easing = FastOutSlowInEasing), RepeatMode.Reverse),
        label = "breath",
    )
    Box(
        modifier
            .size(size)
            .graphicsLayer {
                alpha = 0.45f + 0.55f * breath
                val scale = 0.85f + 0.2f * breath
                scaleX = scale
                scaleY = scale
            }.background(color, CircleShape),
    )
}

/** Three dots: the agent has the prompt and has said nothing yet. */
@Composable
fun WaitingDots(
    modifier: Modifier = Modifier,
    color: Color = MaterialTheme.colorScheme.onSurfaceVariant,
) {
    if (reducedMotion()) {
        Row(modifier, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            repeat(3) { StatusDot(color.copy(alpha = 0.6f), size = 5.dp) }
        }
        return
    }
    val time by rememberInfiniteTransition("dots").animateFloat(
        0f,
        1f,
        infiniteRepeatable(tween(CollieMotion.DOTS_MS * 2, easing = LinearEasing)),
        label = "time",
    )
    val lift = with(LocalDensity.current) { 2.5.dp.toPx() }
    Row(modifier, horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
        repeat(3) { dot ->
            Box(
                Modifier
                    .size(5.dp)
                    .graphicsLayer {
                        // Each dot rises and falls once a period, a beat after the one before.
                        val t = ((time * 2 - dot * 0.2f) % 2f + 2f) % 2f
                        val up = if (t < 1f) kotlin.math.sin(t * Math.PI).toFloat() else 0f
                        translationY = -lift * up
                        alpha = 0.35f + 0.65f * up
                    }.background(color, CircleShape),
            )
        }
    }
}

/**
 * A number whose digits roll to a new value, up when it grows and down
 * when it shrinks; only the digits that change move.
 */
@Composable
fun RollingNumber(
    value: Int,
    modifier: Modifier = Modifier,
    style: TextStyle = LocalTextStyle.current,
    color: Color = LocalContentColor.current,
    /** Off when what holds it springs its own width. */
    animateWidth: Boolean = true,
) {
    val text = value.toString()
    val tabular = style.copy(fontFeatureSettings = "tnum", color = color)
    if (reducedMotion()) {
        Text(text, modifier, style = tabular)
        return
    }
    // A digit fewer narrows the row by a spring, not a jump.
    Row((if (animateWidth) modifier.animateContentSize(CollieMotion.StandardSize) else modifier).clipToBounds()) {
        // Keyed by place from the right, so a new leading digit leaves the rest alone.
        for (place in text.length - 1 downTo 0) {
            key(place) {
                AnimatedContent(
                    targetState = value,
                    contentKey = { digit(it, place) },
                    transitionSpec = {
                        val up = targetState > initialState
                        (
                            slideInVertically(CollieMotion.StandardOffset) { if (up) it else -it } +
                                fadeIn(tween(CollieMotion.FADE_FAST_MS))
                        ) togetherWith (
                            slideOutVertically(CollieMotion.StandardOffset) { if (up) -it else it } +
                                fadeOut(tween(CollieMotion.FADE_FAST_MS))
                        )
                    },
                    label = "digit",
                ) { Text(digit(it, place), style = tabular) }
            }
        }
    }
}

/** The digit of [value] at [place] from the right, or nothing past its length. */
private fun digit(
    value: Int,
    place: Int,
): String {
    val text = value.toString()
    return text.getOrNull(text.length - 1 - place)?.toString().orEmpty()
}
