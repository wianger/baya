package dev.wianger.collie.feature.screen

import android.annotation.SuppressLint
import android.content.Context
import android.text.InputType
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewConfiguration
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import dev.wianger.collie.moonlight.Keys
import dev.wianger.collie.moonlight.Moonlight
import dev.wianger.collie.moonlight.Mouse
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

        /** Returns once nothing draws into the surface any more. */
        fun destroyed()
    }

    /** The stream that input goes to, while there is one. */
    @Volatile
    var connection: Moonlight.Connection? = null
        set(value) {
            field?.let { old ->
                old.cancelTouches()
                apply(old, trackpad.cancel())
            }
            field = value
        }

    /** Touches go to the host as touches, if it takes them; else the screen is a trackpad. */
    var touchMode = false
        set(value) {
            if (value != field) connection?.let { apply(it, trackpad.cancel()) }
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

                override fun surfaceDestroyed(holder: SurfaceHolder) = surfaces.destroyed()
            },
        )
        addView(surface, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.CENTER))
    }

    /** The surface fits the view with the stream's shape. */
    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        val width = MeasureSpec.getSize(widthMeasureSpec)
        val height = MeasureSpec.getSize(heightMeasureSpec)
        val scale = minOf(width.toFloat() / streamWidth, height.toFloat() / streamHeight)
        surface.layoutParams.width = (streamWidth * scale).toInt()
        surface.layoutParams.height = (streamHeight * scale).toInt()
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        val stream = connection ?: return true
        if (!touchMode || !stream.takesTouch) {
            pad(stream, event)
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
            MotionEvent.ACTION_CANCEL -> stream.cancelTouches()
        }
        return true
    }

    /** [event] as the trackpad reads it, and what that does to the host's mouse. */
    private fun pad(
        stream: Moonlight.Connection,
        event: MotionEvent,
    ) {
        if (surface.width > 0) trackpad.scale = streamWidth.toFloat() / surface.width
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
        actions: List<MouseAction>,
    ) {
        for (action in actions) {
            when (action) {
                is MouseAction.Move -> stream.move(action.dx, action.dy)
                is MouseAction.Press -> stream.button(action.button.code, down = true)
                is MouseAction.Release -> stream.button(action.button.code, down = false)
                is MouseAction.Scroll -> stream.scroll(action.vertical, action.horizontal)
            }
        }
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
        val w = surface.width.toFloat()
        val h = surface.height.toFloat()
        if (w <= 0f || h <= 0f) return
        stream.touch(
            what,
            event.getPointerId(index),
            ((event.getX(index) - surface.left) / w).coerceIn(0f, 1f),
            ((event.getY(index) - surface.top) / h).coerceIn(0f, 1f),
            event.getPressure(index).coerceIn(0f, 1f),
            event.getTouchMajor(index) / w,
            event.getTouchMinor(index) / h,
        )
    }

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
        return Typing()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val stream = connection
        val key = Keys.virtualKey(event.keyCode)
        if (stream == null || key == null) return super.dispatchKeyEvent(event)
        when (event.action) {
            KeyEvent.ACTION_DOWN -> stream.key(key, true, Keys.modifiers(event.metaState))
            KeyEvent.ACTION_UP -> stream.key(key, false, Keys.modifiers(event.metaState))
            else -> return super.dispatchKeyEvent(event)
        }
        return true
    }

    /** The keyboard's link to the stream: no text is kept here, it all goes to the host. */
    private inner class Typing : BaseInputConnection(this, false) {
        private var composing = ""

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

        override fun sendKeyEvent(event: KeyEvent) = dispatchKeyEvent(event)

        private fun type(text: String) {
            // A new line is Enter on the host, not a typed character.
            text.split('\n').forEachIndexed { i, line ->
                if (i > 0) press(Keys.VK_RETURN)
                connection?.text(line)
            }
        }

        private fun press(key: Int) {
            connection?.key(key, true, 0)
            connection?.key(key, false, 0)
        }
    }
}
