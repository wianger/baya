package dev.wianger.baya

import com.limelight.nvstream.jni.MoonBridge
import com.limelight.preferences.PreferenceConfiguration
import org.junit.Assert.assertArrayEquals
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

    @Test
    fun nativeCryptoChacha20Poly1305MatchesRfc8439AndRejectsTampering() {
        // RFC 8439 Section 2.8.2 AEAD test vector.
        fun hex(s: String): ByteArray =
            s.replace(" ", "").chunked(2).map { it.toInt(16).toByte() }.toByteArray()

        val key = hex(
            "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f"
        )
        val nonce = hex("070000004041424344454647")
        val aad = hex("50515253c0c1c2c3c4c5c6c7")
        val plaintext =
            "Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it."
                .toByteArray(Charsets.UTF_8)
        val expectedCiphertext = hex(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6" +
                "3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36" +
                "92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc" +
                "3ff4def08e4b7a9de576d26586cec64b6116"
        )
        val expectedTag = hex("1ae10b594f09e26a7e902ecbd0600691")

        val sealed = NativeCrypto.chacha20Poly1305Encrypt(key, nonce, plaintext, aad)
        assertArrayEquals(expectedCiphertext + expectedTag, sealed)

        val opened = NativeCrypto.chacha20Poly1305Decrypt(key, nonce, sealed, aad)
        assertArrayEquals(plaintext, opened)

        // Tampered tag must be rejected.
        val tampered = sealed.copyOf()
        tampered[tampered.lastIndex] = (tampered[tampered.lastIndex].toInt() xor 0x01).toByte()
        assertNull(NativeCrypto.chacha20Poly1305Decrypt(key, nonce, tampered, aad))

        // Wrong AAD must be rejected.
        assertNull(NativeCrypto.chacha20Poly1305Decrypt(key, nonce, sealed, byteArrayOf(0)))
    }
}
