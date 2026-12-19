package dev.wianger.collie.moonlight

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.util.Log
import android.view.Surface

/** The phone's hardware decoders for the stream: HEVC where it can, H.264 else. */
internal object Decoders {
    private const val HEVC = MediaFormat.MIMETYPE_VIDEO_HEVC
    private const val AVC = MediaFormat.MIMETYPE_VIDEO_AVC

    /** The core's format mask this phone decodes at [width] × [height] and [fps]. */
    fun formats(
        width: Int,
        height: Int,
        fps: Int,
    ): Int {
        var formats = 0
        if (find(HEVC, width, height, fps) != null) formats = formats or Native.VIDEO_FORMAT_H265
        if (find(AVC, width, height, fps) != null) formats = formats or Native.VIDEO_FORMAT_H264
        return formats
    }

    fun mime(format: Int) = if (format and Native.VIDEO_FORMAT_MASK_H265 != 0) HEVC else AVC

    /** A hardware decoder of [mime] for the size and rate, one with a low-latency mode first. */
    fun find(
        mime: String,
        width: Int,
        height: Int,
        fps: Int,
    ): String? =
        MediaCodecList(MediaCodecList.REGULAR_CODECS)
            .codecInfos
            .filter { !it.isEncoder && it.isHardwareAccelerated && mime in it.supportedTypes }
            .filter {
                it
                    .getCapabilitiesForType(
                        mime,
                    ).videoCapabilities
                    ?.areSizeAndRateSupported(width, height, fps.toDouble()) ==
                    true
            }.sortedByDescending {
                it.getCapabilitiesForType(mime).isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
            }.firstOrNull()
            ?.name
}

/**
 * The stream's frames into [surface]: each frame as soon as it arrives,
 * each picture shown as soon as it is decoded. Frames come on the core's
 * decoder thread; pictures go out on this decoder's own.
 */
internal class Video(
    surface: Surface,
    format: Int,
    width: Int,
    height: Int,
    fps: Int,
    private val failed: (String) -> Unit,
) {
    private val codec: MediaCodec
    private val output: Thread

    @Volatile
    private var stopping = false

    /** Held while a frame goes in, and while the decoder is let go: never both. */
    private val feeding = Any()

    /** The decoder is let go of, its surface with it. */
    private var released = false

    init {
        val mime = Decoders.mime(format)
        val name =
            Decoders.find(mime, width, height, fps)
                ?: throw MoonlightException("this phone has no hardware decoder for $mime at ${width}x$height")
        codec = MediaCodec.createByCodecName(name)
        val media =
            MediaFormat.createVideoFormat(mime, width, height).apply {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, fps)
            }
        try {
            codec.configure(media, surface, null, 0)
            codec.start()
        } catch (e: Exception) {
            codec.release()
            throw MoonlightException("the decoder $name did not start: ${e.message}", e)
        }
        Log.i(TAG, "decoding $mime ${width}x$height@$fps with $name")
        output = Thread(::render, "moonlight-render").apply { start() }
    }

    /** One frame; [Native.DR_NEED_IDR] asks the host for a key frame when it cannot be taken. */
    fun submit(
        frame: ByteArray,
        config: Int,
        length: Int,
        idr: Boolean,
        presentationUs: Long,
    ): Int {
        synchronized(feeding) {
            if (stopping || released) return Native.DR_OK
            return try {
                if (config > 0 && !queue(frame, 0, config, MediaCodec.BUFFER_FLAG_CODEC_CONFIG, presentationUs)) {
                    return Native.DR_NEED_IDR
                }
                val flags = if (idr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                if (queue(frame, config, length - config, flags, presentationUs)) Native.DR_OK else Native.DR_NEED_IDR
            } catch (e: IllegalStateException) {
                if (!stopping) fail(e)
                Native.DR_OK
            }
        }
    }

    private fun queue(
        frame: ByteArray,
        offset: Int,
        length: Int,
        flags: Int,
        presentationUs: Long,
    ): Boolean {
        val index = codec.dequeueInputBuffer(INPUT_WAIT_US)
        if (index < 0) return false
        val buffer = codec.getInputBuffer(index) ?: return false
        if (buffer.capacity() < length) {
            codec.queueInputBuffer(index, 0, 0, presentationUs, 0)
            throw IllegalStateException("a frame of $length bytes is more than the decoder takes")
        }
        buffer.clear()
        buffer.put(frame, offset, length)
        codec.queueInputBuffer(index, 0, length, presentationUs, flags)
        return true
    }

    private fun render() {
        val info = MediaCodec.BufferInfo()
        while (!stopping) {
            try {
                val index = codec.dequeueOutputBuffer(info, OUTPUT_WAIT_US)
                // Halted meanwhile, the picture is let go undrawn: the
                // surface may be on its way out.
                if (index >= 0) codec.releaseOutputBuffer(index, !stopping)
            } catch (e: IllegalStateException) {
                if (!stopping) fail(e)
                return
            }
        }
    }

    private fun fail(e: Exception) {
        Log.e(TAG, "the decoder failed", e)
        stopping = true
        failed("the video decoder failed: ${e.message}")
    }

    /**
     * Nothing more is drawn: the render thread ends within one wait for a
     * picture, not waited for here. Safe from any thread.
     */
    fun halt() {
        stopping = true
    }

    /**
     * No more frames: the render thread ends, waited for to the end even
     * when interrupted (the decoder is let go only once it is not drawing),
     * the interruption given back after.
     */
    fun stop() {
        stopping = true
        var interrupted = false
        while (output.isAlive) {
            try {
                output.join()
            } catch (_: InterruptedException) {
                interrupted = true
            }
        }
        if (interrupted) Thread.currentThread().interrupt()
    }

    /**
     * Lets go of the decoder, and with it the surface: rendering ends and is
     * waited for, a frame going in is waited for, and none goes in after.
     * Safe from any thread, more than once; a stream that has not stopped
     * yet sends frames to nothing.
     */
    fun release() {
        stop()
        synchronized(feeding) {
            if (released) return
            try {
                codec.stop()
            } catch (_: IllegalStateException) {
                // A codec that failed cannot stop; it is released all the same.
            }
            codec.release()
            // Only now: a release that threw is tried again.
            released = true
        }
    }

    private companion object {
        const val TAG = "moonlight"
        const val INPUT_WAIT_US = 100_000L
        const val OUTPUT_WAIT_US = 50_000L
    }
}
