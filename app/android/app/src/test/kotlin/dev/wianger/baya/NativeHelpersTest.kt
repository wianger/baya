package dev.wianger.baya

import com.limelight.nvstream.jni.MoonBridge
import com.limelight.preferences.PreferenceConfiguration
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class NativeHelpersTest {
    @Test
    fun shortcutIdPreservesFullUuidV7AndAvoidsHostPrefixCollision() {
        val longHost = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"
        val idA = NativeHelpers.shortcutId("0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a50", longHost)
        val idB = NativeHelpers.shortcutId("0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a51", longHost)
        assertTrue(idA.length <= 64)
        assertTrue(idB.length <= 64)
        assertNotEquals(idA, idB)
        assertTrue(idA.contains("0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a50"))
    }

    @Test
    fun combineSharedTextDeduplicatesSubjectAndCapsLength() {
        assertNull(NativeHelpers.combineSharedText("   ", ""))
        assertEquals("Only subject", NativeHelpers.combineSharedText(null, "  Only subject "))
        assertEquals("Title\n\nBody text", NativeHelpers.combineSharedText("Body text", "Title"))
        assertEquals("Title already in body", NativeHelpers.combineSharedText("Title already in body", "Title"))
        val huge = "x".repeat(NativeHelpers.MAX_SHARED_TEXT + 500)
        assertEquals(NativeHelpers.MAX_SHARED_TEXT, NativeHelpers.combineSharedText(huge, null)?.length)
    }

    @Test
    fun parseCodecMapsKnownNamesAndDefaultsToAuto() {
        assertEquals(PreferenceConfiguration.FormatOption.FORCE_H264, NativeHelpers.parseCodec("h264"))
        assertEquals(PreferenceConfiguration.FormatOption.FORCE_HEVC, NativeHelpers.parseCodec("hevc"))
        assertEquals(PreferenceConfiguration.FormatOption.FORCE_AV1, NativeHelpers.parseCodec("av1"))
        assertEquals(PreferenceConfiguration.FormatOption.AUTO, NativeHelpers.parseCodec("auto"))
        assertEquals(PreferenceConfiguration.FormatOption.AUTO, NativeHelpers.parseCodec(null))
        assertEquals(PreferenceConfiguration.FormatOption.AUTO, NativeHelpers.parseCodec("unknown"))
    }

    @Test
    fun supportedVideoFormatsRespectsForcedCodecAndHardwareCapabilities() {
        assertEquals(
            MoonBridge.VIDEO_FORMAT_H264,
            NativeHelpers.supportedVideoFormats(
                PreferenceConfiguration.FormatOption.FORCE_H264,
                hevcSupported = true,
                av1Supported = true,
            ),
        )
        assertEquals(
            MoonBridge.VIDEO_FORMAT_H265,
            NativeHelpers.supportedVideoFormats(
                PreferenceConfiguration.FormatOption.FORCE_HEVC,
                hevcSupported = true,
                av1Supported = true,
            ),
        )
        assertEquals(
            MoonBridge.VIDEO_FORMAT_H264,
            NativeHelpers.supportedVideoFormats(
                PreferenceConfiguration.FormatOption.FORCE_HEVC,
                hevcSupported = false,
                av1Supported = false,
            ),
        )
        assertEquals(
            MoonBridge.VIDEO_FORMAT_AV1_MAIN8,
            NativeHelpers.supportedVideoFormats(
                PreferenceConfiguration.FormatOption.FORCE_AV1,
                hevcSupported = true,
                av1Supported = true,
            ),
        )
        assertEquals(
            MoonBridge.VIDEO_FORMAT_H264 or MoonBridge.VIDEO_FORMAT_H265,
            NativeHelpers.supportedVideoFormats(
                PreferenceConfiguration.FormatOption.FORCE_AV1,
                hevcSupported = true,
                av1Supported = false,
            ),
        )
        assertEquals(
            MoonBridge.VIDEO_FORMAT_H264 or MoonBridge.VIDEO_FORMAT_H265 or MoonBridge.VIDEO_FORMAT_AV1_MAIN8,
            NativeHelpers.supportedVideoFormats(
                PreferenceConfiguration.FormatOption.AUTO,
                hevcSupported = true,
                av1Supported = true,
            ),
        )
    }
}
