package dev.wianger.collie.moonlight

import android.annotation.SuppressLint
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.math.BigInteger
import java.net.Socket
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.Principal
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.Signature
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.security.spec.RSAKeyGenParameterSpec
import java.util.Base64
import java.util.Date
import javax.net.ssl.X509KeyManager
import javax.net.ssl.X509TrustManager
import javax.security.auth.x500.X500Principal
import kotlin.time.Duration.Companion.days

/** The phone as the streamer knows it: a certificate and the key that signs for it. */
internal interface ClientIdentity {
    val certificate: X509Certificate
    val privateKey: PrivateKey

    /** The certificate as PEM, as pairing sends it. */
    fun pem(): ByteArray =
        (
            "-----BEGIN CERTIFICATE-----\n" +
                Base64.getMimeEncoder(PEM_LINE, "\n".toByteArray()).encodeToString(certificate.encoded) +
                "\n-----END CERTIFICATE-----\n"
        ).toByteArray()

    fun sign(data: ByteArray): ByteArray =
        Signature.getInstance("SHA256withRSA").run {
            initSign(privateKey)
            update(data)
            sign()
        }

    /** Presents this certificate to the streamer's HTTPS. */
    fun keyManager(): X509KeyManager =
        object : X509KeyManager {
            override fun chooseClientAlias(
                keyType: Array<out String>?,
                issuers: Array<out Principal>?,
                socket: Socket?,
            ) = ALIAS

            override fun getCertificateChain(alias: String?) = arrayOf(certificate)

            override fun getPrivateKey(alias: String?) = privateKey

            override fun getClientAliases(
                keyType: String?,
                issuers: Array<out Principal>?,
            ) = arrayOf(ALIAS)

            override fun chooseServerAlias(
                keyType: String?,
                issuers: Array<out Principal>?,
                socket: Socket?,
            ): String? = null

            override fun getServerAliases(
                keyType: String?,
                issuers: Array<out Principal>?,
            ): Array<String>? = null
        }

    private companion object {
        const val PEM_LINE = 64
        const val ALIAS = "collie"
    }
}

/**
 * The identity in the Android Keystore: an RSA key that never leaves it,
 * with the self-signed certificate the keystore made for it. Made once,
 * gone with the app's data.
 */
internal class KeystoreIdentity private constructor(
    override val certificate: X509Certificate,
    override val privateKey: PrivateKey,
) : ClientIdentity {
    companion object {
        private const val ALIAS = "moonlight-client"
        private const val BITS = 2048
        private const val SERIAL_BITS = 63
        private val VALID = (20 * 365).days

        @Synchronized
        fun load(): KeystoreIdentity {
            val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            if (!store.containsAlias(ALIAS)) generate()
            val entry = store.getEntry(ALIAS, null) as KeyStore.PrivateKeyEntry
            return KeystoreIdentity(entry.certificate as X509Certificate, entry.privateKey)
        }

        private fun generate() {
            val now = System.currentTimeMillis()
            val spec =
                KeyGenParameterSpec
                    .Builder(
                        ALIAS,
                        // Decrypting is how TLS 1.3 signs with it: Conscrypt pads for
                        // RSA-PSS itself and asks the key for raw RSA.
                        KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY or KeyProperties.PURPOSE_DECRYPT,
                    ).setAlgorithmParameterSpec(RSAKeyGenParameterSpec(BITS, RSAKeyGenParameterSpec.F4))
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    // SHA-256 for pairing; the rest, and no digest, for TLS's handshakes.
                    .setDigests(
                        KeyProperties.DIGEST_NONE,
                        KeyProperties.DIGEST_SHA256,
                        KeyProperties.DIGEST_SHA384,
                        KeyProperties.DIGEST_SHA512,
                    ).setSignaturePaddings(
                        KeyProperties.SIGNATURE_PADDING_RSA_PKCS1,
                        KeyProperties.SIGNATURE_PADDING_RSA_PSS,
                    ).setCertificateSubject(X500Principal("CN=NVIDIA GameStream Client"))
                    .setCertificateSerialNumber(BigInteger(SERIAL_BITS, SecureRandom()).inc())
                    .setCertificateNotBefore(Date(now - 1.days.inWholeMilliseconds))
                    .setCertificateNotAfter(Date(now + VALID.inWholeMilliseconds))
                    .build()
            KeyPairGenerator
                .getInstance(KeyProperties.KEY_ALGORITHM_RSA, "AndroidKeyStore")
                .apply { initialize(spec) }
                .generateKeyPair()
        }
    }
}

/**
 * Trusts exactly [pinned]: the certificate the streamer gave while pairing. A self-signed
 * streamer has no chain to check, so the platform's validation cannot apply; this refuses
 * anything else rather than trusting more.
 */
@SuppressLint("CustomX509TrustManager")
internal class PinnedTrust(
    private val pinned: X509Certificate,
) : X509TrustManager {
    override fun checkServerTrusted(
        chain: Array<out X509Certificate>?,
        authType: String?,
    ) {
        if (chain.isNullOrEmpty() || chain[0] != pinned) throw PinMismatch()
    }

    override fun checkClientTrusted(
        chain: Array<out X509Certificate>?,
        authType: String?,
    ) = throw CertificateException("a client trusts no clients")

    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
}

/** The streamer showed a certificate other than the one paired with. */
internal class PinMismatch : CertificateException("not the certificate paired with")
