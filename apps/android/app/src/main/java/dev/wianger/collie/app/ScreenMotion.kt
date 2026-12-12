package dev.wianger.collie.app

import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.LinearEasing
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
 * Going back: the screen slides off to the right, shrinking a little, and
 * home, solid beneath it all along, drifts back into place. Nothing fades,
 * so nothing shows through anything.
 *
 * A back gesture scrubs this transition by its progress and, on release,
 * plays the rest, so it is linear: the screen moves with the thumb, and
 * what is left after release is the same share of the way.
 */
internal fun backExit(): ExitTransition =
    slideOutHorizontally(tween(BACK_MS, easing = LinearEasing)) { it } +
        scaleOut(tween(BACK_MS, easing = LinearEasing), targetScale = BACK_SCALE)

internal fun backEnter(): EnterTransition = slideInHorizontally(tween(BACK_MS, easing = LinearEasing)) { -it / 10 }

private const val BACK_MS = 300
private const val BACK_SCALE = 0.94f
