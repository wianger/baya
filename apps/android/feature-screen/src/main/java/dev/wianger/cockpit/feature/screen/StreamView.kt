package dev.wianger.cockpit.feature.screen

import android.annotation.SuppressLint
import android.content.Context
import android.text.InputType
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import dev.wianger.cockpit.moonlight.Keys
import dev.wianger.cockpit.moonlight.Moonlight
import dev.wianger.cockpit.moonlight.Touch

/**
 * Where the host's desktop is shown: a surface of the stream's size, fitted
 * to the view; touches on it reach the desktop as touches, and the keyboard
 * types into it.
 */
@SuppressLint("ViewConstructor")
internal class StreamView(
    context: Context,
    private val streamWidth: Int,
    private val streamHeight: Int,
    private val surfaces: Surfaces,
) : FrameLayout(context) {
    /** The surface's life, which a stream must not outlive. */
    interface Surfaces {
        fun created(holder: SurfaceHolder)

        /** Returns once nothing draws into the surface any more. */
        fun destroyed()
    }

    /** The stream that input goes to, while there is one. */
    @Volatile
    var connection: Moonlight.Connection? = null
        set(value) {
            field?.cancelTouches()
            field = value
        }

    private val surface = SurfaceView(context)

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        keepScreenOn = true
        surface.holder.setFixedSize(streamWidth, streamHeight)
        surface.holder.addCallback(
            object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) = surfaces.created(holder)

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
