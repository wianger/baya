package dev.wianger.baya

import com.limelight.nvstream.jni.MoonBridge
import com.limelight.preferences.PreferenceConfiguration

/**
 * Pure Kotlin helpers shared by Android native bridges ([Launcher], [Moonlight])
 * so core logic is covered by fast JVM unit tests without requiring an emulator.
 */
internal object NativeHelpers {
    const val MAX_SHARED_TEXT = 20_000

    fun combineSharedText(text: String?, subject: String?): String? {
        val cleanText = text?.trim()
        val cleanSubject = subject?.trim()
        val whole = when {
            cleanText.isNullOrEmpty() -> cleanSubject
            cleanSubject.isNullOrEmpty() || cleanText.contains(cleanSubject) -> cleanText
            else -> "$cleanSubject\n\n$cleanText"
        }
        return whole?.takeIf { it.isNotEmpty() }?.take(MAX_SHARED_TEXT)
    }

    /**
     * Keeps the full session id (UUIDv7) ahead of a short host prefix so
     * simultaneous sessions on the same host never collide after 64 chars.
     */
    fun shortcutId(sessionId: String, host: String): String =
        "session:$sessionId:${host.take(16)}".take(64)

    fun parseCodec(name: String?): PreferenceConfiguration.FormatOption = when (name) {
        "h264" -> PreferenceConfiguration.FormatOption.FORCE_H264
        "hevc" -> PreferenceConfiguration.FormatOption.FORCE_HEVC
        "av1" -> PreferenceConfiguration.FormatOption.FORCE_AV1
        else -> PreferenceConfiguration.FormatOption.AUTO
    }

    fun supportedVideoFormats(
        codec: PreferenceConfiguration.FormatOption,
        hevcSupported: Boolean,
        av1Supported: Boolean,
    ): Int = when (codec) {
        PreferenceConfiguration.FormatOption.FORCE_H264 -> MoonBridge.VIDEO_FORMAT_H264
        PreferenceConfiguration.FormatOption.FORCE_HEVC ->
            if (hevcSupported) MoonBridge.VIDEO_FORMAT_H265 else MoonBridge.VIDEO_FORMAT_H264
        PreferenceConfiguration.FormatOption.FORCE_AV1 -> when {
            av1Supported -> MoonBridge.VIDEO_FORMAT_AV1_MAIN8
            hevcSupported -> MoonBridge.VIDEO_FORMAT_H264 or MoonBridge.VIDEO_FORMAT_H265
            else -> MoonBridge.VIDEO_FORMAT_H264
        }
        PreferenceConfiguration.FormatOption.AUTO -> {
            var formats = MoonBridge.VIDEO_FORMAT_H264
            if (hevcSupported) formats = formats or MoonBridge.VIDEO_FORMAT_H265
            if (av1Supported) formats = formats or MoonBridge.VIDEO_FORMAT_AV1_MAIN8
            formats
        }
    }
}
