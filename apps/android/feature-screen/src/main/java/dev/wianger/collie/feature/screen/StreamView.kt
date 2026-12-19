package dev.wianger.collie.feature.screen

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Rect
import android.text.InputType
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewConfiguration
import android.view.WindowInsets
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import dev.wianger.collie.moonlight.Keys
import dev.wianger.collie.moonlight.Moonlight
import dev.wianger.collie.moonlight.Mouse
import dev.wianger.collie.moonlight.Refused
import dev.wianger.collie.moonlight.Touch

/**
 * Where the host's desktop is shown: a surface of the stream's size, fitted
 * to the view. Touches on it drive the host's mouse as a trackpad would, or
 * reach the desktop as touches when [touchMode] is on and the host takes
 * them; the keyboard types into it.
 */
@SuppressLint("ViewConstructor")
internal class StreamView(
    context: Context,
    private val surfaces: Surfaces,
) : FrameLayout(context) {
    /** The surface's life, which a stream must not outlive. */
    interface Surfaces {
        /** A surface is there; [fit] gives it a stream's size, on the main thread. */
        fun created(
            holder: SurfaceHolder,
            fit: (Int, Int) -> Unit,
        )

        /** [holder]'s surface goes: returns once nothing draws into it any more. */
        fun destroyed(holder: SurfaceHolder)
    }

    /**
     * The stream that input goes to, while there is one; set on the main
     * thread. The same stream again changes nothing. Another lets go of
     * whatever the last one was being given, and the keyboard starts afresh.
     */
    var connection: Moonlight.Connection? = null
        set(value) {
            if (value === field) return
            field?.let { old -> letGo(old) }
            field = value
            // A new stream's pointer is wherever the host has it: found afresh.
            cursor = null
            // The keyboard's composing word was for the last stream: its
            // link is dropped (and with it the word) and a new one made.
            context.getSystemService(InputMethodManager::class.java).restartInput(this)
        }

    /**
     * Touches stop going anywhere until every finger has been lifted: a
     * gesture begun on one stream, or in one mode, does not go on in another.
     */
    private var awaitingDown = false

    /** Calls off whatever touches and trackpad gestures [stream] was being given. */
    private fun letGo(stream: Moonlight.Connection) {
        releaseKeys(stream)
        stream.cancelTouches()
        refusedFingers.clear()
        apply(stream, trackpad.cancel())
        local = false
        lastCentre = null
        lastSpan = 0f
        awaitingDown = true
    }

    /** Told whether the picture is zoomed, as that changes. */
    var onZoomed: ((Boolean) -> Unit)? = null

    /** Told when a press, a touch or typing was not taken, and why. */
    var onRefused: ((Refused) -> Unit)? = null

    /** Says [why] a press was not taken, if it was not. */
    private fun said(why: Refused?) {
        if (why != null) onRefused?.invoke(why)
    }

    private val viewport = Viewport()

    /** Where the phone has put the host's pointer, in the stream's pixels; unknown until it first moves it. */
    private var cursor: Point? = null

    /** Touch mode: two fingers zoom and pan the picture, until every finger is up. */
    private var local = false
    private var lastSpan = 0f
    private var lastCentre: Point? = null

    /** Touches go to the host as touches, if it takes them; else the screen is a trackpad. */
    var touchMode = false
        set(value) {
            if (value != field) connection?.let(::letGo)
            field = value
        }

    private val trackpad =
        Trackpad(resources.displayMetrics.density, ViewConfiguration.get(context).scaledTouchSlop.toFloat())

    private val surface = SurfaceView(context)

    // The stream's size; until it is known, the surface's shape does not matter.
    private var streamWidth = 16
    private var streamHeight = 9

    /** The stream will be [width] × [height]: the surface takes that size and shape. */
    fun fit(
        width: Int,
        height: Int,
    ) {
        if (width == streamWidth && height == streamHeight) return
        streamWidth = width
        streamHeight = height
        surface.holder.setFixedSize(width, height)
        requestLayout()
    }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        keepScreenOn = true
        surface.holder.addCallback(
            object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) = surfaces.created(holder, ::fit)

                override fun surfaceChanged(
                    holder: SurfaceHolder,
                    format: Int,
                    width: Int,
                    height: Int,
                ) = Unit

                override fun surfaceDestroyed(holder: SurfaceHolder) = surfaces.destroyed(holder)
            },
        )
        addView(surface, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.CENTER))
    }

    /** What the camera's cutout takes from each edge. */
    private var cutout = Edges.NONE

    override fun onApplyWindowInsets(insets: WindowInsets): WindowInsets {
        val taken = insets.getInsetsIgnoringVisibility(WindowInsets.Type.displayCutout())
        val edges = Edges(taken.left, taken.top, taken.right, taken.bottom)
        if (edges != cutout) {
            cutout = edges
            requestLayout()
        }
        return super.onApplyWindowInsets(insets)
    }

    /** Where the surface goes: the stream's shape, clear of the cutout. */
    private var frame = Frame(0, 0, 0, 0)

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        frame =
            fitted(
                MeasureSpec.getSize(widthMeasureSpec),
                MeasureSpec.getSize(heightMeasureSpec),
                streamWidth,
                streamHeight,
                cutout,
            )
        surface.layoutParams.width = frame.width
        surface.layoutParams.height = frame.height
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    override fun onLayout(
        changed: Boolean,
        left: Int,
        top: Int,
        right: Int,
        bottom: Int,
    ) {
        super.onLayout(changed, left, top, right, bottom)
        surface.layout(frame.left, frame.top, frame.left + frame.width, frame.top + frame.height)
        viewport.layout(
            width.toFloat(),
            height.toFloat(),
            surface.left.toFloat(),
            surface.top.toFloat(),
            surface.width.toFloat(),
            surface.height.toFloat(),
        )
        shown()
    }

    /** The whole picture again. */
    fun unzoom() {
        viewport.reset()
        shown()
    }

    /** The surface drawn as the viewport has it. */
    private fun shown() {
        val wasZoomed = surface.scaleX > 1f
        surface.pivotX = 0f
        surface.pivotY = 0f
        surface.scaleX = viewport.scale
        surface.scaleY = viewport.scale
        surface.translationX = viewport.dx
        surface.translationY = viewport.dy
        if (viewport.zoomed != wasZoomed) onZoomed?.invoke(viewport.zoomed)
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        val stream = connection ?: return true
        if (awaitingDown) {
            if (event.actionMasked != MotionEvent.ACTION_DOWN) return true
            awaitingDown = false
        }
        if (!touchMode || !stream.takesTouch) {
            pad(stream, event)
            return true
        }
        if (local || event.pointerCount >= 2) {
            zoomLocally(stream, event)
            return true
        }
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN ->
                send(
                    stream,
                    event,
                    event.actionIndex,
                    Touch.DOWN,
                )
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> send(stream, event, event.actionIndex, Touch.UP)
            MotionEvent.ACTION_MOVE -> for (i in 0 until event.pointerCount) send(stream, event, i, Touch.MOVE)
            MotionEvent.ACTION_CANCEL -> {
                stream.cancelTouches()
                refusedFingers.clear()
            }
        }
        return true
    }

    /**
     * Two fingers in touch mode zoom and pan the picture here: whatever the
     * first finger began on the host is called off, and the host hears
     * nothing more until every finger is up.
     */
    private fun zoomLocally(
        stream: Moonlight.Connection,
        event: MotionEvent,
    ) {
        if (!local) {
            stream.cancelTouches()
            refusedFingers.clear()
            local = true
            lastCentre = null
        }
        when (event.actionMasked) {
            MotionEvent.ACTION_POINTER_DOWN, MotionEvent.ACTION_POINTER_UP -> lastCentre = null
            MotionEvent.ACTION_MOVE -> {
                val n = event.pointerCount
                val centre =
                    Point(
                        (0 until n).map(event::getX).average().toFloat(),
                        (0 until n).map(event::getY).average().toFloat(),
                    )
                val span =
                    if (n >=
                        2
                    ) {
                        Point(event.getX(0), event.getY(0)).distance(Point(event.getX(1), event.getY(1)))
                    } else {
                        0f
                    }
                val last = lastCentre
                if (last != null && lastSpan > 0f && span > 0f) {
                    viewport.zoom(span / lastSpan, centre.x, centre.y, centre.x - last.x, centre.y - last.y)
                    shown()
                }
                lastCentre = centre
                lastSpan = span
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> local = false
        }
    }

    /** [event] as the trackpad reads it, and what that does to the host's mouse. */
    private fun pad(
        stream: Moonlight.Connection,
        event: MotionEvent,
    ) {
        // A finger's travel moves the pointer as far as it shows: less when zoomed.
        if (surface.width > 0) trackpad.scale = streamWidth / (surface.width * viewport.scale)
        val index = event.actionIndex
        val id = event.getPointerId(index)
        val actions =
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> trackpad.down(id, event.getX(index), event.getY(index), event.eventTime)
                MotionEvent.ACTION_POINTER_DOWN -> {
                    trackpad.pointerDown(id, event.getX(index), event.getY(index))
                    emptyList()
                }
                MotionEvent.ACTION_MOVE ->
                    trackpad.move(
                        (0 until event.pointerCount).associate {
                            event.getPointerId(it) to
                                Point(event.getX(it), event.getY(it))
                        },
                        event.eventTime,
                    )
                MotionEvent.ACTION_POINTER_UP -> trackpad.pointerUp(id, event.eventTime)
                MotionEvent.ACTION_UP -> trackpad.up(id, event.getX(index), event.getY(index), event.eventTime)
                MotionEvent.ACTION_CANCEL -> trackpad.cancel()
                else -> emptyList()
            }
        apply(stream, actions)
    }

    private fun apply(
        stream: Moonlight.Connection,
        actions: List<PadAction>,
    ) {
        for (action in actions) {
            when (action) {
                is PadAction.Move -> point(stream, action.dx, action.dy)
                is PadAction.Press -> {
                    // With the pointer where the phone shows it, whatever
                    // moves before were refused.
                    val code = action.button.code
                    val refused =
                        pressOnce(
                            cursor,
                            at = { stream.press(code, it.x.toInt(), it.y.toInt(), streamWidth, streamHeight) },
                            plain = { stream.button(code, down = true) },
                        )
                    if (refused == null) buttons += code
                    said(refused)
                }
                // A press not taken has nothing to let go.
                is PadAction.Release ->
                    if (buttons.remove(
                            action.button.code,
                        )
                    ) {
                        stream.button(action.button.code, down = false)
                    }
                is PadAction.Scroll -> stream.scroll(action.vertical, action.horizontal)
                is PadAction.Zoom -> {
                    viewport.zoom(action.factor, action.focus.x, action.focus.y, action.dx, action.dy)
                    shown()
                }
            }
        }
    }

    /**
     * Moves the pointer by ([dx], [dy]) of the stream's pixels, sent as where
     * it now is: the phone knows its place, and a zoomed view follows it.
     * Unknown, it starts from the middle of the screen.
     */
    private fun point(
        stream: Moonlight.Connection,
        dx: Int,
        dy: Int,
    ) {
        val from = cursor ?: Point(streamWidth / 2f, streamHeight / 2f)
        val to =
            Point(
                (from.x + dx).coerceIn(0f, streamWidth - 1f),
                (from.y + dy).coerceIn(0f, streamHeight - 1f),
            )
        cursor = to
        stream.position(to.x.toInt(), to.y.toInt(), streamWidth, streamHeight)
        viewport.follow(to.x / streamWidth, to.y / streamHeight)
        shown()
    }

    private val Button.code
        get() =
            when (this) {
                Button.Left -> Mouse.LEFT
                Button.Right -> Mouse.RIGHT
            }

    private fun send(
        stream: Moonlight.Connection,
        event: MotionEvent,
        index: Int,
        what: Int,
    ) {
        // The picture as shown, zoomed or not.
        val w = surface.width * viewport.scale
        val h = surface.height * viewport.scale
        if (w <= 0f || h <= 0f) return
        val finger = event.getPointerId(index)
        // A finger whose touch was refused moves and lifts on nothing.
        if (what != Touch.DOWN && finger in refusedFingers) {
            if (what == Touch.UP) refusedFingers.remove(finger)
            return
        }
        val at = viewport.toStream(event.getX(index), event.getY(index))
        val refused =
            stream.touch(
                what,
                event.getPointerId(index),
                at.x,
                at.y,
                event.getPressure(index).coerceIn(0f, 1f),
                event.getTouchMajor(index) / w,
                event.getTouchMinor(index) / h,
            )
        // A finger's moves come many a second: only a refused touch is said.
        if (what == Touch.DOWN) {
            if (refused != null) refusedFingers += finger
            said(refused)
        }
    }

    /** Fingers whose touch the stream refused: their moves and lift are not sent. */
    private val refusedFingers = HashSet<Int>()

    /** Mouse buttons this view holds down on the host. */
    private val buttons = HashSet<Int>()

    // The keyboard: what it commits is typed as text, its edits and keys as keys.

    fun showKeyboard() {
        requestFocus()
        context.getSystemService(InputMethodManager::class.java).showSoftInput(this, 0)
    }

    fun hideKeyboard() {
        context.getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(windowToken, 0)
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(info: EditorInfo): InputConnection {
        info.inputType = InputType.TYPE_CLASS_TEXT
        info.imeOptions =
            EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_ACTION_NONE
        return Typing(connection)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean = keyTo(connection, event) || super.dispatchKeyEvent(event)

    /** Sends a hardware or keyboard key to [stream]; false if it is not one for the host. */
    private fun keyTo(
        stream: Moonlight.Connection?,
        event: KeyEvent,
    ): Boolean {
        val key = Keys.virtualKey(event.keyCode)
        if (stream == null || key == null) return false
        val modifiers = Keys.modifiers(event.metaState)
        early.values.removeAll { event.eventTime - it > EARLY_UP_MS }
        when (event.action) {
            KeyEvent.ACTION_DOWN ->
                if (early[key] == event.downTime) {
                    // Its up came first: the press is over, and is sent whole.
                    early.remove(key)
                    val refused = stream.key(key, true, modifiers)
                    if (refused == null) stream.key(key, false, modifiers)
                    said(refused)
                } else {
                    val refused = stream.key(key, true, modifiers)
                    // A press not taken is not held: its up has nothing to let go.
                    if (refused == null) held[key] = event.downTime
                    said(refused)
                }
            KeyEvent.ACTION_UP ->
                if (held.remove(key) != null) {
                    stream.key(key, false, modifiers)
                } else {
                    early[key] = event.downTime
                }
            else -> return false
        }
        return true
    }

    /**
     * Keys this view holds down on the host, by virtual key: the down time
     * of the press. A key is let go of only once it is held, and every key
     * held is let go of when the stream changes or the view loses focus, so
     * the host never keeps one down (it would repeat it).
     */
    private val held = HashMap<Int, Long>()

    /**
     * Ups that came before their downs, by virtual key: the down time they
     * belong to. A keyboard app passes some keys on later than others, so a
     * key's up can overtake its down.
     */
    private val early = HashMap<Int, Long>()

    /** Lets go of every key held on [stream]. */
    private fun releaseKeys(stream: Moonlight.Connection) {
        for (key in held.keys) stream.key(key, false, 0)
        held.clear()
        early.clear()
        for (button in buttons) stream.button(button, down = false)
        buttons.clear()
    }

    override fun onFocusChanged(
        gainFocus: Boolean,
        direction: Int,
        previouslyFocusedRect: Rect?,
    ) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
        if (!gainFocus) connection?.let(::releaseKeys)
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        if (!hasWindowFocus) connection?.let(::releaseKeys)
    }

    /**
     * The keyboard's link to the stream it was made for, [bound]: no text is
     * kept here, it all goes to the host, and nothing goes once another
     * stream (or none) is shown.
     */
    private inner class Typing(
        private val bound: Moonlight.Connection?,
    ) : BaseInputConnection(this, false) {
        private var composing = ""

        /** The stream, while it is still the one shown. */
        private val stream get() = bound?.takeIf { it === connection }

        override fun setComposingText(
            text: CharSequence,
            newCursorPosition: Int,
        ): Boolean {
            // A word being composed stays on the keyboard until committed.
            composing = text.toString()
            return true
        }

        override fun finishComposingText(): Boolean {
            type(composing)
            composing = ""
            return true
        }

        override fun commitText(
            text: CharSequence,
            newCursorPosition: Int,
        ): Boolean {
            composing = ""
            type(text.toString())
            return true
        }

        override fun deleteSurroundingText(
            beforeLength: Int,
            afterLength: Int,
        ): Boolean {
            repeat(beforeLength) { press(Keys.VK_BACK) }
            repeat(afterLength) { press(Keys.VK_DELETE) }
            return true
        }

        override fun sendKeyEvent(event: KeyEvent) = keyTo(stream, event)

        /** Types [text], a new line as Enter: all of it, or none of it and said. */
        private fun type(text: String) {
            said(stream?.type(text) ?: return)
        }

        private fun press(key: Int) {
            stream?.let { press(it, key) }
        }

        private fun press(
            to: Moonlight.Connection,
            key: Int,
        ) {
            val refused = to.key(key, true, 0)
            // A press not taken has nothing to let go.
            if (refused == null) to.key(key, false, 0)
            said(refused)
        }
    }
}

/** Pixels taken from each edge of a view. */
internal data class Edges(
    val left: Int,
    val top: Int,
    val right: Int,
    val bottom: Int,
) {
    companion object {
        val NONE = Edges(0, 0, 0, 0)
    }
}

/** A rectangle in a view. */
internal data class Frame(
    val left: Int,
    val top: Int,
    val width: Int,
    val height: Int,
)

/**
 * A [streamWidth] × [streamHeight] picture as large as a [width] × [height]
 * view shows it without the [cutout]'s edges: centred on the panel, moved
 * only as far as it must to clear the cutout.
 */
internal fun fitted(
    width: Int,
    height: Int,
    streamWidth: Int,
    streamHeight: Int,
    cutout: Edges,
): Frame {
    val room =
        (width - cutout.left - cutout.right).coerceAtLeast(1) to
            (height - cutout.top - cutout.bottom).coerceAtLeast(1)
    val scale = minOf(room.first.toFloat() / streamWidth, room.second.toFloat() / streamHeight)
    val w = (streamWidth * scale).toInt()
    val h = (streamHeight * scale).toInt()
    val x = ((width - w) / 2).coerceIn(cutout.left, (width - cutout.right - w).coerceAtLeast(cutout.left))
    val y = ((height - h) / 2).coerceIn(cutout.top, (height - cutout.bottom - h).coerceAtLeast(cutout.top))
    return Frame(x, y, w, h)
}

/** How long an up that came before its down is waited on. */
private const val EARLY_UP_MS = 1_000L

/**
 * One press, however it goes: [at] where the phone shows the pointer, if
 * it shows one, else [plain]. A press taken answers null, which is never a
 * reason to press again.
 */
internal fun <R> pressOnce(
    cursor: Point?,
    at: (Point) -> R,
    plain: () -> R,
): R = if (cursor != null) at(cursor) else plain()
