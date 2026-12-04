package dev.wianger.cockpit.core

import android.graphics.Bitmap
import android.view.Surface
import dev.wianger.cockpit.ffi.BackendView
import dev.wianger.cockpit.ffi.KeyView
import dev.wianger.cockpit.ffi.ModsView
import dev.wianger.cockpit.ffi.NativeWindows
import dev.wianger.cockpit.ffi.RenderDiagnostics
import dev.wianger.cockpit.ffi.RenderSettings
import dev.wianger.cockpit.ffi.TerminalException
import dev.wianger.cockpit.ffi.TerminalListener
import dev.wianger.cockpit.ffi.TerminalView
import dev.wianger.cockpit.ffi.ThemeView
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean

/** How a terminal is drawn. */
enum class RenderBackend { Vulkan, Gles, Canvas }

data class RenderFailure(
    val backend: RenderBackend,
    val why: String,
)

/** What the diagnostics page shows of a terminal's renderer. */
data class RenderInfo(
    /** Null until the renderer has chosen. */
    val backend: RenderBackend?,
    val adapter: String,
    val failures: List<RenderFailure>,
    val maskPages: Int,
    val colorPages: Int,
    val glyphs: Int,
    val overflowed: Long,
    val evicted: Long,
    val frames: Long,
    val lastFrameUs: Long,
    val surfaceWidth: Int,
    val surfaceHeight: Int,
    val cols: Int,
    val rows: Int,
    val cellWidth: Int,
    val cellHeight: Int,
    val fontPx: Int,
)

/** A terminal's colours, each `0xRRGGBB`. */
data class TerminalColors(
    val foreground: Int,
    val background: Int,
    val cursor: Int,
    val cursorText: Int,
    val preeditBackground: Int,
    /** Colours 0–15. */
    val palette: List<Int>,
)

/** The person's choices for every terminal, kept across runs. */
data class RenderPrefs(
    /** The font size, in sp. */
    val fontSp: Float = DEFAULT_FONT_SP,
    val disableVulkan: Boolean = false,
    val disableGles: Boolean = false,
) {
    companion object {
        const val DEFAULT_FONT_SP = 13f
        const val MIN_FONT_SP = 8f
        const val MAX_FONT_SP = 24f
    }
}

/** The fonts the terminal draws with, bundled with the app. */
class TerminalFonts(
    val regular: ByteArray,
    val italic: ByteArray,
    val symbols: ByteArray,
)

/** A key that is not text, or text with a modifier held. */
sealed interface Key {
    data class Text(
        val text: String,
    ) : Key

    data object Enter : Key

    data object Tab : Key

    data object Backspace : Key

    data object Escape : Key

    data object Up : Key

    data object Down : Key

    data object Left : Key

    data object Right : Key

    data object Home : Key

    data object End : Key

    data object PageUp : Key

    data object PageDown : Key

    data object Insert : Key

    data object Delete : Key

    /** F1 to F12. */
    data class Function(
        val n: Int,
    ) : Key
}

data class Mods(
    val shift: Boolean = false,
    val alt: Boolean = false,
    val ctrl: Boolean = false,
    val meta: Boolean = false,
) {
    val any get() = shift || alt || ctrl || meta

    operator fun plus(other: Mods) =
        Mods(shift || other.shift, alt || other.alt, ctrl || other.ctrl, meta || other.meta)

    companion object {
        val NONE = Mods()
    }
}

/**
 * A host's terminal on screen: attached while this lives, drawn by its own
 * render thread into a window, or into [picture]s when no GPU will draw.
 * [close] detaches it.
 */
class LiveTerminal internal constructor(
    open: (TerminalListener) -> TerminalView,
    private val onClose: () -> Unit,
) : AutoCloseable {
    private val closed = AtomicBoolean(false)

    private val infoState = MutableStateFlow<RenderInfo?>(null)
    private val pictureState = MutableStateFlow<Bitmap?>(null)

    /** The renderer's choice of backend and how it went. */
    val info: StateFlow<RenderInfo?> = infoState.asStateFlow()

    /** The latest picture, when the backend is [RenderBackend.Canvas]. */
    val picture: StateFlow<Bitmap?> = pictureState.asStateFlow()

    private val view =
        open(
            object : TerminalListener {
                override fun onBackend(diagnostics: RenderDiagnostics) {
                    infoState.value = diagnostics.toInfo()
                }

                override fun onPicture(
                    width: UInt,
                    height: UInt,
                    pixels: ByteArray,
                ) {
                    // A new bitmap each time: the one on screen is never written.
                    val bitmap = Bitmap.createBitmap(width.toInt(), height.toInt(), Bitmap.Config.ARGB_8888)
                    bitmap.isPremultiplied = true
                    bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(pixels))
                    pictureState.value = bitmap
                }
            },
        )

    /** Draws into [surface] from now on; false when it has no window. */
    fun attach(
        surface: Surface,
        width: Int,
        height: Int,
    ): Boolean {
        val id = NativeWindows.acquire(surface)
        if (id == 0L) return false
        return try {
            view.attachWindow(id.toULong(), width.toUInt(), height.toUInt())
            true
        } catch (e: TerminalException) {
            NativeWindows.release(id)
            false
        }
    }

    /** Lets go of the window; returns once the render thread has. */
    fun detach() = view.detachWindow()

    /** Draws [picture]s for a view this big instead of a window. */
    fun canvas(
        width: Int,
        height: Int,
    ) = view.canvas(width.toUInt(), height.toUInt())

    fun resize(
        width: Int,
        height: Int,
    ) = view.resize(width.toUInt(), height.toUInt())

    fun focus(focused: Boolean) = view.focus(focused)

    /** The keyboard's composing text, shown at the cursor and sent nowhere. */
    fun preedit(text: String) = view.preedit(text)

    /** Text the keyboard committed. */
    fun type(text: String) = view.typeText(text)

    fun key(
        key: Key,
        mods: Mods = Mods.NONE,
    ) = view.key(key.toFfi(), ModsView(mods.shift, mods.alt, mods.ctrl, mods.meta))

    fun paste(text: String) = view.paste(text)

    /** A pinch under way: [scale] since it began, centred on [x], [y]. */
    fun pinch(
        scale: Float,
        x: Float,
        y: Float,
    ) = view.pinch(scale, x, y)

    fun pinchEnd() = view.pinchEnd()

    fun pan(
        dx: Float,
        dy: Float,
    ) = view.pan(dx, dy)

    fun settings(
        fontPx: Int,
        colors: TerminalColors,
        prefs: RenderPrefs,
    ) = view.settings(renderSettings(fontPx, colors, prefs))

    /** Takes the terminal over at the size a view [width]×[height] holds. */
    fun takeOver(
        width: Int,
        height: Int,
    ) = view.takeOver(view.gridFor(width.toUInt(), height.toUInt()))

    fun diagnostics(): RenderInfo = view.diagnostics().toInfo()

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        view.close()
        onClose()
    }
}

internal fun renderSettings(
    fontPx: Int,
    colors: TerminalColors,
    prefs: RenderPrefs,
) = RenderSettings(
    fontPx = fontPx.toUInt(),
    theme =
        ThemeView(
            foreground = colors.foreground.toUInt(),
            background = colors.background.toUInt(),
            cursor = colors.cursor.toUInt(),
            cursorText = colors.cursorText.toUInt(),
            preeditBackground = colors.preeditBackground.toUInt(),
            palette = colors.palette.map { it.toUInt() },
        ),
    disableVulkan = prefs.disableVulkan,
    disableGles = prefs.disableGles,
)

private fun BackendView.toBackend() =
    when (this) {
        BackendView.VULKAN -> RenderBackend.Vulkan
        BackendView.GLES -> RenderBackend.Gles
        BackendView.CANVAS -> RenderBackend.Canvas
    }

private fun RenderDiagnostics.toInfo() =
    RenderInfo(
        backend = backend?.toBackend(),
        adapter = adapter,
        failures = failures.map { RenderFailure(it.backend.toBackend(), it.why) },
        maskPages = maskPages.toInt(),
        colorPages = colorPages.toInt(),
        glyphs = glyphs.toInt(),
        overflowed = overflowed.toLong(),
        evicted = evicted.toLong(),
        frames = frames.toLong(),
        lastFrameUs = lastFrameUs.toLong(),
        surfaceWidth = surfaceWidth.toInt(),
        surfaceHeight = surfaceHeight.toInt(),
        cols = cols.toInt(),
        rows = rows.toInt(),
        cellWidth = cellWidth.toInt(),
        cellHeight = cellHeight.toInt(),
        fontPx = fontPx.toInt(),
    )

private fun Key.toFfi(): KeyView =
    when (this) {
        is Key.Text -> KeyView.Char(text)
        Key.Enter -> KeyView.Enter
        Key.Tab -> KeyView.Tab
        Key.Backspace -> KeyView.Backspace
        Key.Escape -> KeyView.Escape
        Key.Up -> KeyView.Up
        Key.Down -> KeyView.Down
        Key.Left -> KeyView.Left
        Key.Right -> KeyView.Right
        Key.Home -> KeyView.Home
        Key.End -> KeyView.End
        Key.PageUp -> KeyView.PageUp
        Key.PageDown -> KeyView.PageDown
        Key.Insert -> KeyView.Insert
        Key.Delete -> KeyView.Delete
        is Key.Function -> KeyView.Function(n.toUByte())
    }
