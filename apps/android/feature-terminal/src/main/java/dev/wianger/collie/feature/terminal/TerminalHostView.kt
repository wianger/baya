package dev.wianger.collie.feature.terminal

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Rect
import android.text.InputType
import android.view.GestureDetector
import android.view.HapticFeedbackConstants
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.WindowInsets
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import android.widget.OverScroller
import androidx.core.net.toUri
import dev.wianger.collie.core.Key
import dev.wianger.collie.core.LiveTerminal
import dev.wianger.collie.core.Mods

/**
 * Where a terminal is drawn and typed into: a [SurfaceView] its renderer
 * draws into, or the renderer's pictures when no GPU will draw; the
 * keyboard's text and keys, pinches and drags all go to [terminal].
 *
 * [sticky] are the modifiers latched on the key bar; [used] releases them.
 * A long press on an image opens its original with [onImage]; taps stay
 * the program's.
 */
@SuppressLint("ViewConstructor")
internal class TerminalHostView(
    context: Context,
    private val terminal: LiveTerminal,
    private val sticky: () -> Mods,
    private val used: () -> Unit,
    private val onImage: (key: String) -> Unit,
) : FrameLayout(context) {
    private val surface = SurfaceView(context)
    private var attached = false
    private var pictures = Pictures.Off
    private var picture: Bitmap? = null
    private val pictureRect = Rect()

    private enum class Pictures { Off, Waiting, Drawing }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        setWillNotDraw(false)
        surface.holder.addCallback(
            object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) = Unit

                override fun surfaceChanged(
                    holder: SurfaceHolder,
                    format: Int,
                    width: Int,
                    height: Int,
                ) {
                    if (attached) {
                        terminal.resize(width, height)
                    } else {
                        attached = terminal.attach(holder.surface, width, height)
                    }
                }

                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    // The renderer must let go before the surface goes.
                    if (attached) terminal.detach()
                    attached = false
                }
            },
        )
        addView(surface, LayoutParams(MATCH_PARENT, MATCH_PARENT))
    }

    /** No GPU draws: from now on the renderer's pictures are shown here. */
    fun useCanvas() {
        if (pictures != Pictures.Off) return
        pictures = Pictures.Waiting
        removeView(surface)
        if (width > 0 && height > 0) startCanvas(width, height)
    }

    private fun startCanvas(
        w: Int,
        h: Int,
    ) {
        pictures = Pictures.Drawing
        terminal.canvas(w, h)
    }

    fun show(bitmap: Bitmap?) {
        picture = bitmap
        invalidate()
    }

    override fun onSizeChanged(
        w: Int,
        h: Int,
        oldw: Int,
        oldh: Int,
    ) {
        super.onSizeChanged(w, h, oldw, oldh)
        when (pictures) {
            Pictures.Off -> Unit
            Pictures.Waiting -> if (w > 0 && h > 0) startCanvas(w, h)
            Pictures.Drawing -> terminal.resize(w, h)
        }
    }

    override fun onDraw(c: Canvas) {
        super.onDraw(c)
        val shown = picture ?: return
        if (pictures != Pictures.Drawing) return
        pictureRect.set(0, 0, shown.width, shown.height)
        c.drawBitmap(shown, pictureRect, pictureRect, null)
    }

    // Touch: a tap opens a link or brings the keyboard, a drag pans and
    // scrolls through history (flung, it goes on as lists do), a pinch
    // zooms.

    private var pinchScale = 1f

    private val selection = TerminalSelection(this, terminal)

    /** The touches of this gesture go to a selection handle. */
    private var onHandle = false

    /** Where the finger is, or was let go: what the wheel scrolls. */
    private var touchX = 0f
    private var touchY = 0f

    /** Moves the picture and the rows, and the selection's handles with them. */
    private fun pan(
        dx: Float,
        dy: Float,
    ): Float {
        val moved = terminal.pan(dx, dy, touchX, touchY)
        selection.place()
        return moved
    }

    /** The platform's fling, fed to the terminal frame by frame. */
    private val fling = OverScroller(context)
    private var flungTo = 0

    private val flinging =
        object : Runnable {
            override fun run() {
                if (!fling.computeScrollOffset()) return
                val step = (fling.currY - flungTo).toFloat()
                flungTo = fling.currY
                // An edge stops it, as at the end of a list.
                if (step != 0f && pan(0f, step) != step) {
                    fling.forceFinished(true)
                    return
                }
                postOnAnimation(this)
            }
        }

    private fun stopFling() {
        fling.forceFinished(true)
        removeCallbacks(flinging)
    }

    private val scaler =
        ScaleGestureDetector(
            context,
            object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
                override fun onScaleBegin(detector: ScaleGestureDetector): Boolean {
                    pinchScale = 1f
                    return true
                }

                override fun onScale(detector: ScaleGestureDetector): Boolean {
                    pinchScale *= detector.scaleFactor
                    terminal.pinch(pinchScale, detector.focusX, detector.focusY)
                    return true
                }

                override fun onScaleEnd(detector: ScaleGestureDetector) = terminal.pinchEnd()
            },
        )

    private val gestures =
        GestureDetector(
            context,
            object : GestureDetector.SimpleOnGestureListener() {
                override fun onDown(e: MotionEvent): Boolean {
                    stopFling()
                    return true
                }

                override fun onSingleTapUp(e: MotionEvent): Boolean {
                    if (selection.active) {
                        selection.end()
                        return true
                    }
                    val link = terminal.linkAt(e.x, e.y)
                    if (link == null) showKeyboard() else open(link)
                    return true
                }

                override fun onLongPress(e: MotionEvent) {
                    if (scaler.isInProgress) return
                    val image = terminal.imageAt(e.x, e.y)
                    if (image != null) {
                        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                        onImage(image)
                    } else if (selection.start(e.x, e.y)) {
                        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                    }
                }

                override fun onFling(
                    e1: MotionEvent?,
                    e2: MotionEvent,
                    velocityX: Float,
                    velocityY: Float,
                ): Boolean {
                    if (scaler.isInProgress) return false
                    touchX = e2.x
                    touchY = e2.y
                    flungTo = 0
                    fling.fling(0, 0, 0, velocityY.toInt(), 0, 0, Int.MIN_VALUE, Int.MAX_VALUE)
                    postOnAnimation(flinging)
                    return true
                }

                override fun onScroll(
                    e1: MotionEvent?,
                    e2: MotionEvent,
                    distanceX: Float,
                    distanceY: Float,
                ): Boolean {
                    if (scaler.isInProgress) return false
                    touchX = e2.x
                    touchY = e2.y
                    pan(-distanceX, -distanceY)
                    return true
                }
            },
        )

    /** Opens [link] where the system opens addresses. */
    private fun open(link: String) {
        val intent = Intent(Intent.ACTION_VIEW, link.toUri()).addCategory(Intent.CATEGORY_BROWSABLE)
        try {
            context.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            // Nothing opens it: the tap does what a tap elsewhere does.
            showKeyboard()
        }
    }

    override fun onDetachedFromWindow() {
        stopFling()
        selection.end()
        super.onDetachedFromWindow()
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        scaler.onTouchEvent(event)
        gestures.onTouchEvent(event)
        return true
    }

    /** Every touch is the terminal's, but those that take a handle. */
    override fun onInterceptTouchEvent(ev: MotionEvent): Boolean {
        if (ev.actionMasked == MotionEvent.ACTION_DOWN) onHandle = selection.owns(ev)
        return !onHandle
    }

    /**
     * Whether the person wants the keyboard: set by a tap, kept from when
     * the window last lost focus. Android shows the keyboard by itself for a
     * focused text editor whenever the window regains focus; this keeps it
     * hidden when the person had put it away.
     */
    private var keyboardWanted = false

    fun showKeyboard() {
        keyboardWanted = true
        requestFocus()
        context.getSystemService(InputMethodManager::class.java).showSoftInput(this, 0)
    }

    override fun onFocusChanged(
        gainFocus: Boolean,
        direction: Int,
        previouslyFocusedRect: Rect?,
    ) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
        terminal.focus(gainFocus && hasWindowFocus())
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        if (!hasWindowFocus) keyboardWanted = rootWindowInsets?.isVisible(WindowInsets.Type.ime()) == true
        super.onWindowFocusChanged(hasWindowFocus)
        terminal.focus(hasWindowFocus && isFocused)
    }

    // Typing.

    /** Text with the latched modifiers: one character keeps them, as a key. */
    fun typeText(text: String) {
        selection.end()
        val mods = sticky()
        if (mods.any && text.codePointCount(0, text.length) == 1) {
            terminal.key(Key.Text(text), mods)
            used()
        } else {
            terminal.type(text)
        }
    }

    /** Pastes [text], as the program asked for pastes to come. */
    fun paste(text: String) {
        selection.end()
        terminal.paste(text)
    }

    /**
     * [key] with the latched modifiers, kept for the next press: a key held
     * down repeats with them until [letGo].
     */
    fun hold(key: Key) {
        selection.end()
        terminal.key(key, sticky())
    }

    /** The held key is let go: its latched modifiers are used. */
    fun letGo() = used()

    /** [key] with the latched modifiers and [held] ones. */
    fun press(
        key: Key,
        held: Mods = Mods.NONE,
    ) {
        selection.end()
        terminal.key(key, held + sticky())
        used()
    }

    override fun onCheckIsTextEditor() = keyboardWanted

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions =
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or
            EditorInfo.IME_ACTION_NONE
        return Connection()
    }

    /**
     * The keyboard's side: composing text is shown, not sent; committed text
     * is sent and forgotten, so the editor is only ever the composition.
     */
    private inner class Connection : BaseInputConnection(this@TerminalHostView, true) {
        override fun setComposingText(
            text: CharSequence?,
            newCursorPosition: Int,
        ): Boolean {
            super.setComposingText(text, newCursorPosition)
            showComposing()
            return true
        }

        override fun setComposingRegion(
            start: Int,
            end: Int,
        ): Boolean {
            super.setComposingRegion(start, end)
            showComposing()
            return true
        }

        override fun commitText(
            text: CharSequence?,
            newCursorPosition: Int,
        ): Boolean {
            super.commitText(text, newCursorPosition)
            flush()
            return true
        }

        override fun finishComposingText(): Boolean {
            super.finishComposingText()
            flush()
            return true
        }

        override fun deleteSurroundingText(
            beforeLength: Int,
            afterLength: Int,
        ): Boolean {
            val editable = editable
            if (editable.isNullOrEmpty()) {
                // Nothing composed: the keyboard's backspace is the terminal's.
                repeat(beforeLength) { press(Key.Backspace) }
                repeat(afterLength) { press(Key.Delete) }
                return true
            }
            super.deleteSurroundingText(beforeLength, afterLength)
            showComposing()
            return true
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean = dispatchKeyEvent(event)

        private fun showComposing() {
            val editable = editable ?: return
            val start = getComposingSpanStart(editable)
            val end = getComposingSpanEnd(editable)
            terminal.preedit(if (start in 0..<end) editable.substring(start, end) else "")
        }

        private fun flush() {
            val editable = editable ?: return
            val text = editable.toString()
            editable.clear()
            terminal.preedit("")
            if (text.isNotEmpty()) typeText(text)
        }
    }

    override fun onKeyDown(
        keyCode: Int,
        event: KeyEvent,
    ): Boolean {
        val held = Mods(event.isShiftPressed, event.isAltPressed, event.isCtrlPressed, event.isMetaPressed)
        val key = KEYS[keyCode] ?: function(keyCode)
        if (key != null) {
            press(key, held)
            return true
        }
        val char = event.getUnicodeChar(event.metaState and KeyEvent.META_SHIFT_MASK)
        // Nothing to type, or a dead key waiting for its letter.
        if (char <= 0 || char and KeyCharacterMap.COMBINING_ACCENT != 0) return super.onKeyDown(keyCode, event)
        val text = String(Character.toChars(char))
        // Shift is in the character already.
        val mods = held.copy(shift = false) + sticky().copy(shift = false)
        if (mods.any) {
            selection.end()
            terminal.key(Key.Text(text), mods)
            used()
        } else {
            typeText(text)
        }
        return true
    }

    private fun function(keyCode: Int): Key? =
        (keyCode - KeyEvent.KEYCODE_F1 + 1).takeIf { it in 1..FUNCTION_KEYS }?.let { Key.Function(it) }

    private companion object {
        const val FUNCTION_KEYS = 12

        val KEYS =
            mapOf(
                KeyEvent.KEYCODE_ENTER to Key.Enter,
                KeyEvent.KEYCODE_NUMPAD_ENTER to Key.Enter,
                KeyEvent.KEYCODE_TAB to Key.Tab,
                KeyEvent.KEYCODE_DEL to Key.Backspace,
                KeyEvent.KEYCODE_FORWARD_DEL to Key.Delete,
                KeyEvent.KEYCODE_ESCAPE to Key.Escape,
                KeyEvent.KEYCODE_DPAD_UP to Key.Up,
                KeyEvent.KEYCODE_DPAD_DOWN to Key.Down,
                KeyEvent.KEYCODE_DPAD_LEFT to Key.Left,
                KeyEvent.KEYCODE_DPAD_RIGHT to Key.Right,
                KeyEvent.KEYCODE_MOVE_HOME to Key.Home,
                KeyEvent.KEYCODE_MOVE_END to Key.End,
                KeyEvent.KEYCODE_PAGE_UP to Key.PageUp,
                KeyEvent.KEYCODE_PAGE_DOWN to Key.PageDown,
                KeyEvent.KEYCODE_INSERT to Key.Insert,
            )
    }
}
