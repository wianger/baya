package dev.wianger.collie.feature.screen

/**
 * How the stream's picture sits in the view when zoomed. Unzoomed, it is
 * fitted and centred at [frameLeft], [frameTop], [frameWidth] ×
 * [frameHeight] of a view [viewWidth] × [viewHeight]; zoomed by [scale]
 * and shifted by [dx], [dy], it always covers the view where it is larger
 * and is centred where it is not. All in the view's pixels.
 */
internal class Viewport {
    var scale = 1f
        private set
    var dx = 0f
        private set
    var dy = 0f
        private set

    private var viewWidth = 0f
    private var viewHeight = 0f
    private var frameLeft = 0f
    private var frameTop = 0f
    private var frameWidth = 0f
    private var frameHeight = 0f

    val zoomed get() = scale > 1f + ZOOMED

    /** The view and the fitted picture changed: the zoom keeps, its shift settles in. */
    fun layout(
        viewWidth: Float,
        viewHeight: Float,
        frameLeft: Float,
        frameTop: Float,
        frameWidth: Float,
        frameHeight: Float,
    ) {
        this.viewWidth = viewWidth
        this.viewHeight = viewHeight
        this.frameLeft = frameLeft
        this.frameTop = frameTop
        this.frameWidth = frameWidth
        this.frameHeight = frameHeight
        settle()
    }

    /** Zooms by [factor] about ([focusX], [focusY]), which stays over the same spot, then shifts by ([panX], [panY]). */
    fun zoom(
        factor: Float,
        focusX: Float,
        focusY: Float,
        panX: Float = 0f,
        panY: Float = 0f,
    ) {
        val next = (scale * factor).coerceIn(1f, MAX_SCALE)
        val left = focusX - (focusX - (frameLeft + dx)) * next / scale
        val top = focusY - (focusY - (frameTop + dy)) * next / scale
        scale = next
        dx = left - frameLeft + panX
        dy = top - frameTop + panY
        settle()
    }

    fun pan(
        x: Float,
        y: Float,
    ) {
        dx += x
        dy += y
        settle()
    }

    /** Back to the whole picture. */
    fun reset() {
        scale = 1f
        dx = 0f
        dy = 0f
        settle()
    }

    /**
     * Keeps the stream's point ([u], [v]), each 0 to 1 across the picture,
     * out of the view's outer band, shifting the view as little as needed.
     */
    fun follow(
        u: Float,
        v: Float,
    ) {
        if (!zoomed) return
        val (x, y) = toView(u, v)
        val bandX = viewWidth * BAND
        val bandY = viewHeight * BAND
        dx +=
            when {
                x < bandX -> bandX - x
                x > viewWidth - bandX -> viewWidth - bandX - x
                else -> 0f
            }
        dy +=
            when {
                y < bandY -> bandY - y
                y > viewHeight - bandY -> viewHeight - bandY - y
                else -> 0f
            }
        settle()
    }

    /** Where the stream's point ([u], [v]) is shown in the view. */
    fun toView(
        u: Float,
        v: Float,
    ) = Point(frameLeft + dx + u * frameWidth * scale, frameTop + dy + v * frameHeight * scale)

    /** The stream's point, each 0 to 1 across the picture, under the view's ([x], [y]); outside it, the nearest edge. */
    fun toStream(
        x: Float,
        y: Float,
    ) = Point(
        ((x - frameLeft - dx) / (frameWidth * scale)).coerceIn(0f, 1f),
        ((y - frameTop - dy) / (frameHeight * scale)).coerceIn(0f, 1f),
    )

    /** One axis: larger than the view, it covers it; else it is centred. */
    private fun axis(
        shift: Float,
        start: Float,
        size: Float,
        view: Float,
    ): Float {
        val shown = size * scale
        return if (shown <= view) {
            (view - shown) / 2 - start
        } else {
            shift.coerceIn(view - shown - start, -start)
        }
    }

    private fun settle() {
        if (frameWidth <= 0f || frameHeight <= 0f) return
        dx = axis(dx, frameLeft, frameWidth, viewWidth)
        dy = axis(dy, frameTop, frameHeight, viewHeight)
    }

    private companion object {
        const val MAX_SCALE = 4f

        /** Below this, zoom counts as none. */
        const val ZOOMED = 0.01f

        /** The outer part of the view the followed pointer is kept out of. */
        const val BAND = 0.18f
    }
}
