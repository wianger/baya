package dev.wianger.cockpit.moonlight

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack

/**
 * The stream's sound, decoded by the core, played at once: a short buffer,
 * and what does not fit is dropped rather than let the sound fall behind.
 */
internal class Audio(
    channels: Int,
    sampleRate: Int,
    samplesPerFrame: Int,
) {
    private val track: AudioTrack

    init {
        if (channels != 2) throw MoonlightException("the host sent $channels audio channels, not 2")
        val format =
            AudioFormat
                .Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(sampleRate)
                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                .build()
        val minimum =
            AudioTrack.getMinBufferSize(
                sampleRate,
                AudioFormat.CHANNEL_OUT_STEREO,
                AudioFormat.ENCODING_PCM_16BIT,
            )
        val frames = samplesPerFrame * channels * Short.SIZE_BYTES * BUFFERED_FRAMES
        track =
            AudioTrack
                .Builder()
                .setAudioAttributes(
                    AudioAttributes
                        .Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_UNKNOWN)
                        .build(),
                ).setAudioFormat(format)
                .setBufferSizeInBytes(maxOf(minimum, frames))
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build()
        track.play()
    }

    fun play(
        pcm: ShortArray,
        samples: Int,
    ) {
        track.write(pcm, 0, samples, AudioTrack.WRITE_NON_BLOCKING)
    }

    fun stop() {
        track.pause()
        track.flush()
    }

    fun release() = track.release()

    private companion object {
        const val BUFFERED_FRAMES = 8
    }
}
