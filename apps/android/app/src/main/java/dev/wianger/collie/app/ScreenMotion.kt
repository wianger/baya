package dev.wianger.collie.app

import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import dev.wianger.collie.ui.CollieMotion

/** Opening slides a screen in about 28 dp on a phone, over the one it leaves. */
internal fun openEnter(): EnterTransition =
    slideInHorizontally(CollieMotion.StandardOffset) { it / 14 } + fadeIn(tween(CollieMotion.FADE_STANDARD_MS))

internal fun openExit(): ExitTransition =
    slideOutHorizontally(CollieMotion.StandardOffset) { -it / 28 } + fadeOut(tween(CollieMotion.FADE_FAST_MS))

/**
 * Going back, in the shape of the system's back preview: the screen
 * shrinks as it slides away and the one beneath comes forward.
 *
 * A back gesture scrubs this transition by its progress and, on release,
 * plays the rest. So it is one motion from end to end: slide and shrink
 * are linear, so what is left after release is the same share of the way
 * as of the gesture; the fade runs the whole length on a steep curve, so
 * the screen stays all but solid under the thumb (the one beneath never
 * shows through it) and still fades smoothly as it finishes, rather than
 * hanging still and vanishing.
 */
internal fun backExit(): ExitTransition =
    slideOutHorizontally(tween(BACK_MS, easing = LinearEasing)) { it / 8 } +
        scaleOut(tween(BACK_MS, easing = LinearEasing), targetScale = BACK_SCALE) +
        fadeOut(tween(BACK_MS, easing = { it * it * it }))

internal fun backEnter(): EnterTransition =
    slideInHorizontally(tween(BACK_MS, easing = LinearEasing)) { -it / 20 } +
        fadeIn(tween(BACK_MS, easing = LinearOutSlowInEasing))

private const val BACK_MS = 300
private const val BACK_SCALE = 0.9f
