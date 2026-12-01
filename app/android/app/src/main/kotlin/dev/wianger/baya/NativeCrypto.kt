package dev.wianger.baya

import android.os.Handler
import android.os.Looper
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * Native ChaCha20-Poly1305 AEAD acceleration backed by Android's built-in
 * BoringSSL / Conscrypt provider (guaranteed on minSdk 34 / Android 14+).
 *
 * Replaces unmaintained third-party crypto plugins that break AGP 9+.
 */
object NativeCrypto {
    private const val CHANNEL = "dev.wianger.baya/crypto"
    private const val ALGORITHM = "ChaCha20-Poly1305"
    private const val KEY_ALGORITHM = "ChaCha20"
    private const val KEY_LEN = 32
    private const val NONCE_LEN = 12
    private const val TAG_LEN = 16

    private var channel: MethodChannel? = null
    private var worker: ExecutorService? = null
    private val main = Handler(Looper.getMainLooper())

    fun attach(messenger: BinaryMessenger) {
        detach()
        val exec = Executors.newSingleThreadExecutor { r ->
            Thread(r, "baya-native-crypto").apply { isDaemon = true }
        }
        worker = exec
        channel = MethodChannel(messenger, CHANNEL).also { ch ->
            ch.setMethodCallHandler { call, result ->
                when (call.method) {
                    "chacha20_encrypt" -> {
                        val key = call.argument<ByteArray>("key")
                        val nonce = call.argument<ByteArray>("nonce")
                        val plaintext = call.argument<ByteArray>("plaintext")
                        val aad = call.argument<ByteArray>("aad") ?: ByteArray(0)
                        if (key == null || nonce == null || plaintext == null) {
                            result.error("invalid_args", "missing key, nonce, or plaintext", null)
                            return@setMethodCallHandler
                        }
                        exec.execute {
                            try {
                                val out = chacha20Poly1305Encrypt(key, nonce, plaintext, aad)
                                main.post { result.success(out) }
                            } catch (e: Exception) {
                                main.post { result.error("crypto_error", e.message ?: "$e", null) }
                            }
                        }
                    }
                    "chacha20_decrypt" -> {
                        val key = call.argument<ByteArray>("key")
                        val nonce = call.argument<ByteArray>("nonce")
                        val ciphertext = call.argument<ByteArray>("ciphertext")
                        val aad = call.argument<ByteArray>("aad") ?: ByteArray(0)
                        if (key == null || nonce == null || ciphertext == null) {
                            result.error("invalid_args", "missing key, nonce, or ciphertext", null)
                            return@setMethodCallHandler
                        }
                        exec.execute {
                            try {
                                val out = chacha20Poly1305Decrypt(key, nonce, ciphertext, aad)
                                main.post { result.success(out) }
                            } catch (e: Exception) {
                                main.post { result.error("crypto_error", e.message ?: "$e", null) }
                            }
                        }
                    }
                    else -> result.notImplemented()
                }
            }
        }
    }

    fun detach() {
        channel?.setMethodCallHandler(null)
        channel = null
        worker?.shutdown()
        worker = null
    }

    /**
     * Encrypts [plaintext] with RFC 8439 ChaCha20-Poly1305 and returns
     * `ciphertext || tag` (plaintext.size + 16 bytes).
     */
    fun chacha20Poly1305Encrypt(
        key: ByteArray,
        nonce: ByteArray,
        plaintext: ByteArray,
        aad: ByteArray = ByteArray(0),
    ): ByteArray {
        require(key.size == KEY_LEN) { "key must be $KEY_LEN bytes" }
        require(nonce.size == NONCE_LEN) { "nonce must be $NONCE_LEN bytes" }
        val cipher = Cipher.getInstance(ALGORITHM)
        cipher.init(Cipher.ENCRYPT_MODE, SecretKeySpec(key, KEY_ALGORITHM), IvParameterSpec(nonce))
        if (aad.isNotEmpty()) cipher.updateAAD(aad)
        return cipher.doFinal(plaintext)
    }

    /**
     * Decrypts `ciphertext || tag` with RFC 8439 ChaCha20-Poly1305.
     * Returns `null` if the Poly1305 tag fails authentication.
     */
    fun chacha20Poly1305Decrypt(
        key: ByteArray,
        nonce: ByteArray,
        ciphertextWithTag: ByteArray,
        aad: ByteArray = ByteArray(0),
    ): ByteArray? {
        require(key.size == KEY_LEN) { "key must be $KEY_LEN bytes" }
        require(nonce.size == NONCE_LEN) { "nonce must be $NONCE_LEN bytes" }
        if (ciphertextWithTag.size < TAG_LEN) return null
        val cipher = Cipher.getInstance(ALGORITHM)
        cipher.init(Cipher.DECRYPT_MODE, SecretKeySpec(key, KEY_ALGORITHM), IvParameterSpec(nonce))
        if (aad.isNotEmpty()) cipher.updateAAD(aad)
        return try {
            cipher.doFinal(ciphertextWithTag)
        } catch (_: AEADBadTagException) {
            null
        }
    }
}
