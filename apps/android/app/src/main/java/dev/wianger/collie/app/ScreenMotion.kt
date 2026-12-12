package dev.wianger.collie.app

import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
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
 * shrinks a little as it slides away, solid until the last stretch so the
 * one beneath never shows through it, while that one comes forward.
 * Tweens, not springs, so a back gesture scrubs them one to one with the
 * thumb.
 */
internal fun backExit(): ExitTransition =
    slideOutHorizontally(tween(BACK_MS)) { it / 10 } +
        scaleOut(tween(BACK_MS), targetScale = BACK_SCALE) +
        fadeOut(tween(BACK_FADE_MS, delayMillis = BACK_MS - BACK_FADE_MS))

internal fun backEnter(): EnterTransition = slideInHorizontally(tween(BACK_MS)) { -it / 20 } + fadeIn(tween(BACK_MS))

private const val BACK_MS = 300
private const val BACK_FADE_MS = 90
private const val BACK_SCALE = 0.92f
