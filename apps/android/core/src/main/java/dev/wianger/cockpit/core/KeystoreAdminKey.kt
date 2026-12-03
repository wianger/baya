package dev.wianger.cockpit.core

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import dev.wianger.cockpit.ffi.KeystoreSigner
import dev.wianger.cockpit.ffi.SignerException
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec

/**
 * The Admin's Ed25519 signing key, generated inside the TEE (design §4, P0
 * result: Pixel 10a KeyMint supports Ed25519 in the TEE, not in StrongBox).
 * The private key never leaves the Keystore; Rust asks for signatures
 * through [KeystoreSigner].
 */
internal class KeystoreAdminKey(
    private val alias: String,
) : KeystoreSigner {
    private val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }

    init {
        if (!keyStore.containsAlias(alias)) generate()
    }

    private val privateKey: PrivateKey get() = keyStore.getKey(alias, null) as PrivateKey

    private fun generate() {
        val spec =
            KeyGenParameterSpec
                .Builder(alias, KeyProperties.PURPOSE_SIGN)
                .setAlgorithmParameterSpec(ECGenParameterSpec("ed25519"))
                .setDigests(KeyProperties.DIGEST_NONE)
                .build()
        KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE).run {
            initialize(spec)
            generateKeyPair()
        }
    }

    /** The raw key: the last 32 bytes of the X.509 SubjectPublicKeyInfo. */
    override fun publicKey(): ByteArray {
        val spki = keyStore.getCertificate(alias).publicKey.encoded
        check(spki.size == SPKI_PREFIX.size + 32 && spki.copyOfRange(0, SPKI_PREFIX.size).contentEquals(SPKI_PREFIX)) {
            "not an Ed25519 public key"
        }
        return spki.copyOfRange(SPKI_PREFIX.size, spki.size)
    }

    override fun sign(message: ByteArray): ByteArray =
        try {
            Signature.getInstance("Ed25519").run {
                initSign(privateKey)
                update(message)
                sign()
            }
        } catch (e: Exception) {
            throw SignerException.Failed("${e.javaClass.simpleName}: ${e.message}")
        }

    /**
     * Where the key lives. Ed25519 private keys report the OID 1.3.101.112
     * as their algorithm, which KeyFactory does not accept, so try the
     * names AndroidKeyStore may register.
     */
    fun securityLevel(): String {
        for (algorithm in listOf(privateKey.algorithm, "EC", "Ed25519").distinct()) {
            val info =
                runCatching {
                    KeyFactory.getInstance(algorithm, ANDROID_KEYSTORE).getKeySpec(privateKey, KeyInfo::class.java)
                }.getOrNull() ?: continue
            return when (info.securityLevel) {
                KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT -> "TEE"
                KeyProperties.SECURITY_LEVEL_STRONGBOX -> "StrongBox"
                KeyProperties.SECURITY_LEVEL_SOFTWARE -> "software"
                else -> "level ${info.securityLevel}"
            }
        }
        return "unknown"
    }

    private companion object {
        const val ANDROID_KEYSTORE = "AndroidKeyStore"

        /** DER header of an Ed25519 SubjectPublicKeyInfo (RFC 8410). */
        val SPKI_PREFIX =
            byteArrayOf(0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00)
    }
}
