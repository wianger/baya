package dev.wianger.collie.feature.terminal

import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Rect
import android.view.ActionMode
import android.view.Menu
import android.view.MenuItem
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.Toast
import androidx.core.view.isVisible
import dev.wianger.collie.core.LiveTerminal
import dev.wianger.collie.core.SelectionEnds
import kotlin.math.max
import kotlin.math.min

/**
 * Selecting a terminal's text as text is selected elsewhere on the phone:
 * a long press takes a word or a link, the theme's handles move its ends
 * (scrolling when held at an edge), and the floating toolbar copies it.
 * The picture holds still until the selection ends.
 */
internal class TerminalSelection(
    private val host: FrameLayout,
    private val terminal: LiveTerminal,
) {
    private val context = host.context
    private val first = Handle(android.R.attr.textSelectHandleLeft, last = false, hotspot = 0.75f)
    private val last = Handle(android.R.attr.textSelectHandleRight, last = true, hotspot = 0.25f)
    private var mode: ActionMode? = null

    val active: Boolean get() = mode != null

    /** Selects the word or link at [x], [y]: false if there is none. */
    fun start(
        x: Float,
        y: Float,
    ): Boolean {
        mode?.finish()
        if (!terminal.selectWord(x, y)) return false
        mode = host.startActionMode(Toolbar(), ActionMode.TYPE_FLOATING)
        place()
        return true
    }

    /** Ends the selection; the picture follows the terminal again. */
    fun end() {
        mode?.finish()
    }

    /** The picture moved: the handles go with it. */
    fun place() {
        if (!active) return
        val ends = terminal.selectionHandles() ?: return end()
        first.place(ends.startX, ends.startY)
        last.place(ends.endX, ends.endY)
        mode?.invalidateContentRect()
    }

    /** Whether a touch going down at [event] is on a handle: it is theirs. */
    fun owns(event: MotionEvent): Boolean = active && (first.under(event) || last.under(event))

    private fun clear() {
        mode = null
        terminal.selectNone()
        first.view.visibility = View.GONE
        last.view.visibility = View.GONE
        edge.stop()
    }

    private fun copy() {
        val text = terminal.selectedText()
        if (text == null) {
            Toast.makeText(context, R.string.terminal_copy_loading, Toast.LENGTH_SHORT).show()
            return
        }
        context
            .getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText(context.getString(R.string.terminal_copy_label), text))
        end()
    }

    private inner class Toolbar : ActionMode.Callback2() {
        override fun onCreateActionMode(
            mode: ActionMode,
            menu: Menu,
        ): Boolean {
            menu.add(Menu.NONE, COPY, Menu.NONE, android.R.string.copy).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
            return true
        }

        override fun onPrepareActionMode(
            mode: ActionMode,
            menu: Menu,
        ) = false

        override fun onActionItemClicked(
            mode: ActionMode,
            item: MenuItem,
        ): Boolean {
            if (item.itemId == COPY) copy()
            return true
        }

        override fun onDestroyActionMode(mode: ActionMode) = clear()

        override fun onGetContentRect(
            mode: ActionMode,
            view: View,
            outRect: Rect,
        ) {
            val ends = terminal.selectionHandles() ?: return super.onGetContentRect(mode, view, outRect)
            val top = min(ends.startY, ends.endY) - ends.lineHeight
            outRect.set(
                min(ends.startX, ends.endX).toInt(),
                top.toInt(),
                max(ends.startX, ends.endX).toInt(),
                max(ends.startY, ends.endY).toInt(),
            )
        }
    }

    /** One of the two ends, as the theme draws its handle. */
    private inner class Handle(
        attr: Int,
        private val last: Boolean,
        private val hotspot: Float,
    ) {
        val view = ImageView(context)

        /** Where the finger took hold, against the end's foot. */
        private var grab = 0f to 0f

        init {
            val styled = context.obtainStyledAttributes(intArrayOf(attr))
            try {
                view.setImageDrawable(styled.getDrawable(0))
            } finally {
                styled.recycle()
            }
            view.visibility = View.GONE
            listen()
            host.addView(view, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        }

        // A handle is dragged, never clicked: there is no click to report.
        @SuppressLint("ClickableViewAccessibility")
        private fun listen() = view.setOnTouchListener { _, event -> drag(event) }

        fun place(
            x: Float,
            y: Float,
        ) {
            val width = view.drawable?.intrinsicWidth ?: 0
            view.x = x - width * hotspot
            view.y = y
            val inside = y >= 0f && y <= host.height + 1f
            view.visibility = if (inside) View.VISIBLE else View.INVISIBLE
        }

        fun under(event: MotionEvent): Boolean =
            view.isVisible &&
                event.x >= view.x &&
                event.x <= view.x + view.width &&
                event.y >= view.y &&
                event.y <= view.y + view.height

        /** The end's foot: the handle's hotspot, in the host. */
        private fun foot(): Pair<Float, Float> {
            val width = view.drawable?.intrinsicWidth ?: 0
            return (view.x + width * hotspot) to view.y
        }

        private fun drag(event: MotionEvent): Boolean {
            val ends = terminal.selectionHandles() ?: return false
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    val (x, y) = foot()
                    grab = (x - event.rawX) to (y - event.rawY)
                }
                MotionEvent.ACTION_MOVE -> {
                    // Aimed at the middle of the row above the foot.
                    val x = event.rawX + grab.first
                    val y = event.rawY + grab.second - ends.lineHeight / 2
                    move(x, y)
                    edge.follow(this, x, y, ends)
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> edge.stop()
            }
            return true
        }

        fun move(
            x: Float,
            y: Float,
        ) {
            terminal.selectMove(last, x, y)
            place()
        }
    }

    /** Scrolls while a handle is held past the top or bottom row. */
    private val edge =
        object : Runnable {
            private var handle: Handle? = null
            private var at = 0f to 0f
            private var speed = 0f

            fun follow(
                handle: Handle,
                x: Float,
                y: Float,
                ends: SelectionEnds,
            ) {
                this.handle = handle
                at = x to y
                val zone = ends.lineHeight
                speed =
                    when {
                        y < zone -> (zone - y) / zone * ends.lineHeight / 3
                        y > host.height - zone -> -(y - (host.height - zone)) / zone * ends.lineHeight / 3
                        else -> 0f
                    }
                host.removeCallbacks(this)
                if (speed != 0f) host.postOnAnimation(this)
            }

            fun stop() {
                speed = 0f
                handle = null
                host.removeCallbacks(this)
            }

            override fun run() {
                val handle = handle ?: return
                if (speed == 0f || terminal.pan(0f, speed, at.first, at.second) == 0f) return
                handle.move(at.first, at.second)
                host.postOnAnimation(this)
            }
        }

    private companion object {
        const val COPY = 1
    }
}
