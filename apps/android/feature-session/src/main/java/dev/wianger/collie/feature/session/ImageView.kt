package dev.wianger.collie.feature.session

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.compose.animation.Crossfade
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.VectorConverter
import androidx.compose.animation.core.exponentialDecay
import androidx.compose.animation.core.spring
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.wianger.collie.ui.EmptyState
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.max
import kotlin.math.min
import dev.wianger.collie.ui.R as Icons

/** What decoding an image's bytes came to. */
private sealed interface Decoded {
    data object Loading : Decoded

    data class Ready(
        val bitmap: Bitmap,
    ) : Decoded

    data object Failed : Decoded
}

/**
 * An image: [preview] (a terminal's copy, already drawn) at once, [original] cross-faded in once
 * decoded, a hairline while it is [loading]. When the original [failed] or cannot be decoded, the
 * preview stays with a quiet note; with no preview that is said in its place. Zoomed and panned
 * about the fingers; the zoom is of the fitted frame, so the original lands where the preview was.
 */
@Composable
internal fun ImageView(
    preview: Bitmap?,
    original: ByteArray?,
    loading: Boolean,
    failed: String?,
    onRetry: () -> Unit,
) {
    val window = LocalWindowInfo.current.containerSize
    val longSide = max(window.width, window.height)
    val decoded by produceState<Decoded>(Decoded.Loading, original, longSide) {
        value =
            if (original == null) {
                Decoded.Loading
            } else {
                withContext(Dispatchers.Default) { decode(original, longSide) }?.let { Decoded.Ready(it) }
                    ?: Decoded.Failed
            }
    }
    val shown = (decoded as? Decoded.Ready)?.bitmap ?: preview
    val zoom = remember { ZoomState() }
    Box(
        Modifier
            .fillMaxSize()
            .background(MaterialTheme.colorScheme.surfaceContainerHighest),
    ) {
        when {
            shown != null ->
                Box(
                    Modifier
                        .fillMaxSize()
                        .padding(16.dp)
                        .onSizeChanged { zoom.frame(Size(it.width.toFloat(), it.height.toFloat()), shown) }
                        .zoomable(zoom),
                ) {
                    Crossfade(shown, label = "image") { bitmap ->
                        Image(
                            bitmap.asImageBitmap(),
                            null,
                            Modifier.fillMaxSize().graphicsLayer {
                                scaleX = zoom.scale.value
                                scaleY = zoom.scale.value
                                translationX = zoom.offset.value.x
                                translationY = zoom.offset.value.y
                            },
                        )
                    }
                }
            decoded == Decoded.Failed ->
                EmptyState(Icons.drawable.ic_triangle_alert, stringResource(R.string.viewer_image_unreadable))
            else ->
                CircularProgressIndicator(Modifier.align(Alignment.Center).size(28.dp), strokeWidth = 2.dp)
        }
        if (preview != null && loading) {
            LinearProgressIndicator(Modifier.fillMaxWidth().align(Alignment.TopCenter))
        }
        val unread = preview != null && (failed != null || decoded == Decoded.Failed)
        if (unread) {
            Surface(
                Modifier.align(Alignment.BottomCenter).padding(16.dp),
                shape = MaterialTheme.shapes.medium,
                color = MaterialTheme.colorScheme.surfaceContainer,
                tonalElevation = 2.dp,
            ) {
                Column(Modifier.padding(start = 16.dp, end = 8.dp, top = 12.dp, bottom = 4.dp)) {
                    Text(
                        stringResource(R.string.viewer_preview_only),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    if (failed != null) {
                        TextButton(onClick = onRetry, Modifier.align(Alignment.End)) {
                            Text(stringResource(R.string.viewer_retry))
                        }
                    }
                }
            }
        }
    }
}

/** How far an image is zoomed and moved, of its frame fitted in the view. */
private class ZoomState {
    val scale = Animatable(1f)
    val offset = Animatable(Offset.Zero, Offset.VectorConverter)

    /** The view's size, and the image fitted in it at scale 1. */
    var view = Size.Zero
        private set
    var fitted = Size.Zero
        private set

    /** The most it zooms: far enough to see the image's own pixels doubled. */
    var most = 4f
        private set

    fun frame(
        size: Size,
        bitmap: Bitmap,
    ) {
        view = size
        val fit = min(size.width / bitmap.width, size.height / bitmap.height)
        fitted = Size(bitmap.width * fit, bitmap.height * fit)
        most = max(4f, 2f / fit)
    }

    /** [wanted] kept within the image: an axis narrower than the view stays centred. */
    fun clamp(
        wanted: Offset,
        scale: Float,
    ): Offset {
        fun axis(
            v: Float,
            image: Float,
            room: Float,
        ): Float {
            val over = (image * scale - room) / 2
            return if (over <= 0) 0f else v.coerceIn(-over, over)
        }
        return Offset(axis(wanted.x, fitted.width, view.width), axis(wanted.y, fitted.height, view.height))
    }

    /** Where the offset goes for the point [at] (from the view's centre) to stay put while zooming to [to]. */
    fun about(
        at: Offset,
        to: Float,
    ): Offset = clamp((offset.value - at) * (to / scale.value) + at, to)
}

/** Pinch about the fingers, drag, fling; a double tap toggles a closer look about the tap. */
private fun Modifier.zoomable(zoom: ZoomState): Modifier =
    pointerInput(zoom) {
        coroutineScope {
            detectTapGestures(onDoubleTap = { tap ->
                val at = tap - Offset(size.width / 2f, size.height / 2f)
                val (to, where) =
                    if (zoom.scale.value > 1.05f) {
                        1f to Offset.Zero
                    } else {
                        2.5f to zoom.about(at, 2.5f)
                    }
                val springy = spring<Float>(Spring.DampingRatioNoBouncy, Spring.StiffnessMediumLow)
                launch { zoom.scale.animateTo(to, springy) }
                launch {
                    zoom.offset.animateTo(where, spring(Spring.DampingRatioNoBouncy, Spring.StiffnessMediumLow))
                }
            })
        }
    }.pointerInput(zoom) {
        coroutineScope {
            awaitEachGesture {
                awaitFirstDown(requireUnconsumed = false)
                launch {
                    zoom.scale.stop()
                    zoom.offset.stop()
                }
                val tracker = VelocityTracker()
                var moved = false
                do {
                    val event = awaitPointerEvent()
                    val factor = event.calculateZoom()
                    val pan = event.calculatePan()
                    val fingers = event.changes.count { it.pressed }
                    // One finger moves only a zoomed image: otherwise it is the page's.
                    if (factor != 1f || (pan != Offset.Zero && (fingers > 1 || zoom.scale.value > 1f))) {
                        val centre = Offset(size.width / 2f, size.height / 2f)
                        val at = event.calculateCentroid(useCurrent = true) - centre
                        val to = (zoom.scale.value * factor).coerceIn(1f, zoom.most)
                        val where = zoom.clamp((zoom.offset.value - at) * (to / zoom.scale.value) + at + pan, to)
                        launch {
                            zoom.scale.snapTo(to)
                            zoom.offset.snapTo(where)
                        }
                        moved = true
                        event.changes.forEach { if (it.positionChanged()) it.consume() }
                    }
                    event.changes.firstOrNull()?.let { tracker.addPosition(it.uptimeMillis, it.position) }
                } while (event.changes.any { it.pressed })
                if (moved && zoom.scale.value > 1f) {
                    val v = tracker.calculateVelocity()
                    val start = zoom.offset.value
                    launch {
                        Animatable(start, Offset.VectorConverter).animateDecay(
                            Offset(v.x, v.y),
                            exponentialDecay(),
                        ) {
                            val kept = zoom.clamp(value, zoom.scale.value)
                            launch { zoom.offset.snapTo(kept) }
                            if (kept != value) launch { stop() }
                        }
                    }
                }
            }
        }
    }

/**
 * [bytes] decoded, scaled down as it is read to at most three times the screen's [longSide] (so a
 * closer look stays sharp) and 16 megapixels; `null` when it cannot be.
 */
private fun decode(
    bytes: ByteArray,
    longSide: Int,
): Bitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    val side = max(longSide * 3, 2048)
    var sample = 1
    while (
        max(bounds.outWidth, bounds.outHeight) / sample > side ||
        bounds.outWidth.toLong() / sample * (bounds.outHeight / sample) > 16L shl 20
    ) {
        sample *= 2
    }
    return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
}
