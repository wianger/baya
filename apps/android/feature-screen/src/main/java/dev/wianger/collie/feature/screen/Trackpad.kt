package dev.wianger.collie.feature.screen

import kotlin.math.hypot
import kotlin.math.min

/** A mouse button the trackpad presses. */
internal enum class Button { Left, Right }

/** What a gesture on the trackpad does to the host's mouse. */
internal sealed interface MouseAction {
    /** Moves the pointer by ([dx], [dy]) of the stream's pixels. */
    data class Move(
        val dx: Int,
        val dy: Int,
    ) : MouseAction

    data class Press(
        val button: Button,
    ) : MouseAction

    data class Release(
        val button: Button,
    ) : MouseAction

    /** Turns the wheels by 120ths of a notch: up and right positive. */
    data class Scroll(
        val vertical: Int,
        val horizontal: Int,
    ) : MouseAction
}

/**
 * The phone's screen as a laptop's trackpad: one finger moves the pointer, a
 * tap clicks, a tap then a held finger drags, two fingers tapped click right
 * and dragged scroll, the content following the fingers as on the phone.
 *
 * Positions are the screen's pixels; [density] is pixels per dp, [slop] the
 * pixels a finger may wander and still tap; [scale] turns screen pixels into
 * the stream's. What falls between whole pixels or notches is kept for the
 * next move, so slow aiming is never rounded away.
 */
internal class Trackpad(
    private val density: Float,
    private val slop: Float,
) {
    var scale = 1f

    private val fingers = HashMap<Int, Point>()
    private var start = Point(0f, 0f)
    private var startTime = 0L
    private var lastTime = 0L
    private var most = 0
    private var moved = false

    /** The gesture is spent (a right click or a scroll ended): the last finger does nothing more. */
    private var spent = false

    /** The left button is held for a drag. */
    private var holding = false
    private var lastTap: Pair<Long, Point>? = null
    private var restX = 0f
    private var restY = 0f
    private var restV = 0f
    private var restH = 0f

    /** The first finger down. */
    fun down(
        id: Int,
        x: Float,
        y: Float,
        time: Long,
    ): List<MouseAction> {
        reset()
        val at = Point(x, y)
        fingers[id] = at
        start = at
        startTime = time
        lastTime = time
        most = 1
        // A finger down soon after a tap, near it, holds the button to drag.
        val tap = lastTap
        lastTap = null
        if (tap != null && time - tap.first <= DRAG_WINDOW_MS && at.distance(tap.second) <= slop * 2) {
            holding = true
            return listOf(MouseAction.Press(Button.Left))
        }
        return emptyList()
    }

    /** Another finger down. */
    fun pointerDown(
        id: Int,
        x: Float,
        y: Float,
    ) {
        fingers[id] = Point(x, y)
        most = maxOf(most, fingers.size)
        if (fingers.size == 2 && !moved) start = centroid()
    }

    /** Where every finger now is. */
    fun move(
        positions: Map<Int, Point>,
        time: Long,
    ): List<MouseAction> {
        val before = centroid()
        val was = fingers.toMap()
        for ((id, at) in positions) if (id in fingers) fingers[id] = at
        val dt = (time - lastTime).coerceAtLeast(1)
        lastTime = time
        if (spent || fingers.isEmpty()) return emptyList()
        return if (fingers.size == 1 && most == 1) {
            val (id, at) = fingers.entries.first()
            val from = was[id] ?: return emptyList()
            if (!moved && at.distance(start) <= slop) return emptyList()
            moved = true
            pointer(at.x - from.x, at.y - from.y, dt)
        } else if (fingers.size >= 2) {
            val now = centroid()
            if (!moved && now.distance(start) <= slop) return emptyList()
            moved = true
            wheels(now.x - before.x, now.y - before.y)
        } else {
            emptyList()
        }
    }

    /** A finger up while another stays. */
    fun pointerUp(
        id: Int,
        time: Long,
    ): List<MouseAction> {
        fingers.remove(id)
        if (spent || most != 2) return emptyList()
        spent = true
        return if (!moved && time - startTime <= TAP_MS) click(Button.Right) else emptyList()
    }

    /** The last finger up. */
    fun up(
        id: Int,
        x: Float,
        y: Float,
        time: Long,
    ): List<MouseAction> {
        fingers.remove(id)
        val actions =
            when {
                holding -> listOf(MouseAction.Release(Button.Left))
                most == 1 && !moved && time - startTime <= TAP_MS -> {
                    lastTap = time to Point(x, y)
                    click(Button.Left)
                }
                else -> emptyList()
            }
        reset()
        return actions
    }

    /** The gesture was taken away: nothing stays pressed. */
    fun cancel(): List<MouseAction> {
        val actions = if (holding) listOf(MouseAction.Release(Button.Left)) else emptyList()
        reset()
        lastTap = null
        return actions
    }

    private fun reset() {
        fingers.clear()
        most = 0
        moved = false
        spent = false
        holding = false
        restV = 0f
        restH = 0f
    }

    /** The pointer moved by a finger's ([dx], [dy]) over [dt] ms: faster moves go further. */
    private fun pointer(
        dx: Float,
        dy: Float,
        dt: Long,
    ): List<MouseAction> {
        val speed = hypot(dx, dy) / density / dt
        val gain = min(1f + GAIN_PER_SPEED * speed, MAX_GAIN)
        restX += dx * scale * gain
        restY += dy * scale * gain
        val x = restX.toInt()
        val y = restY.toInt()
        restX -= x
        restY -= y
        return if (x == 0 && y == 0) emptyList() else listOf(MouseAction.Move(x, y))
    }

    /** Two fingers moved by ([dx], [dy]): the content follows them. */
    private fun wheels(
        dx: Float,
        dy: Float,
    ): List<MouseAction> {
        // Fingers up show what is below: the wheel turns down.
        restV += dy / density * NOTCH_PER_DP
        restH -= dx / density * NOTCH_PER_DP
        val v = restV.toInt()
        val h = restH.toInt()
        restV -= v
        restH -= h
        return if (v == 0 && h == 0) emptyList() else listOf(MouseAction.Scroll(v, h))
    }

    private fun click(button: Button) = listOf(MouseAction.Press(button), MouseAction.Release(button))

    private fun centroid(): Point =
        if (fingers.isEmpty()) {
            start
        } else {
            Point(
                fingers.values.sumOf { it.x.toDouble() }.toFloat() / fingers.size,
                fingers.values.sumOf { it.y.toDouble() }.toFloat() / fingers.size,
            )
        }

    private companion object {
        /** Longest a finger may rest and still tap. */
        const val TAP_MS = 200L

        /** How soon after a tap a finger down drags. */
        const val DRAG_WINDOW_MS = 300L

        /** Speed (dp/ms) adds this much gain, up to [MAX_GAIN]. */
        const val GAIN_PER_SPEED = 0.7f
        const val MAX_GAIN = 2.5f

        /** 120ths of a notch per dp of finger travel: a notch every 30 dp. */
        const val NOTCH_PER_DP = 4f
    }
}

/** A position on the screen, in pixels. */
internal data class Point(
    val x: Float,
    val y: Float,
) {
    fun distance(other: Point) = hypot(x - other.x, y - other.y)
}
