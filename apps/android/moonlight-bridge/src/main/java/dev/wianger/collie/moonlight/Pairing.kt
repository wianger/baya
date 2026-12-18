package dev.wianger.collie.moonlight

import android.annotation.SuppressLint
import java.io.ByteArrayInputStream
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.Signature
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import javax.crypto.Cipher
import javax.crypto.spec.SecretKeySpec

/** The PIN was not the one the host was given. */
class WrongPin : MoonlightException("the host's streamer was given another PIN")

/**
 * GameStream's PIN pairing with a streamer of generation 7 or later, which
 * hashes with SHA-256: each side proves it knows the PIN and signs with its
 * certificate's key, after which HTTPS is pinned to the streamer's
 * certificate, which pairing returns.
 *
 * The pairing is named by [attempt], which the host is told with the PIN:
 * the host finds it by that name, and once the streamer keeps it, lets go
 * of this device's older pairings there ([handed]). Only then does the
 * streamer take this device's certificate, which an older pairing holds
 * too. A failed pairing is left to the host: the streamer has no way to
 * undo it from here.
 */
internal class Pairing(
    private val transport: Transport,
    private val identity: ClientIdentity,
    private val random: SecureRandom = SecureRandom(),
) {
    suspend fun pair(
        pin: String,
        attempt: ULong,
        handed: suspend () -> Unit,
    ): X509Certificate {
        val name = deviceName(attempt)
        val version = transport.get("serverinfo", secure = false).require("appversion")
        val generation = version.substringBefore('.').toIntOrNull()
        if (generation == null || generation < MIN_GENERATION) {
            throw MoonlightException("the host's streamer is too old to pair with ($version)")
        }
        val salt = random(SALT)
        val key = SecretKeySpec(sha256(salt + pin.toByteArray()).copyOf(AES_KEY), "AES")

        // Answered once the PIN is entered on the host.
        val certAnswer =
            step(
                name,
                "phrase" to "getservercert",
                "salt" to hex(salt),
                "clientcert" to hex(identity.pem()),
                call = Call.Person,
            )
        val serverCert =
            certAnswer["plaincert"]?.takeIf { it.isNotEmpty() }?.let(::certificate)
                ?: throw MoonlightException("another device is pairing with the host's streamer")

        try {
            val challenge = random(CHALLENGE)
            val challengeAnswer = step(name, "clientchallenge" to hex(aes(Cipher.ENCRYPT_MODE, key, challenge)))
            val decrypted = aes(Cipher.DECRYPT_MODE, key, unhex(challengeAnswer.require("challengeresponse")))
            val serverResponse = decrypted.copyOfRange(0, HASH)
            val serverChallenge = decrypted.copyOfRange(HASH, HASH + CHALLENGE)

            val clientSecret = random(SECRET)
            val response = sha256(serverChallenge + identity.certificate.signature + clientSecret)
            val secretAnswer = step(name, "serverchallengeresp" to hex(aes(Cipher.ENCRYPT_MODE, key, response)))
            val pairingSecret = unhex(secretAnswer.require("pairingsecret"))
            val serverSecret = pairingSecret.copyOfRange(0, SECRET)
            val serverSignature = pairingSecret.copyOfRange(SECRET, pairingSecret.size)
            if (!verify(serverCert, serverSecret, serverSignature)) {
                throw MoonlightException("the host's streamer did not sign as its certificate says")
            }
            if (!MessageDigest.isEqual(sha256(challenge + serverCert.signature + serverSecret), serverResponse)) {
                throw WrongPin()
            }

            step(name, "clientpairingsecret" to hex(clientSecret + identity.sign(clientSecret)))
            handed()
            transport.serverCert = serverCert
            val done =
                transport.get(
                    "pair",
                    listOf("devicename" to name, "updateState" to "1", "phrase" to "pairchallenge"),
                    call = Call.Change,
                )
            if (done["paired"] != "1") throw MoonlightException("the host's streamer did not finish pairing")
            return serverCert
        } catch (e: Throwable) {
            transport.serverCert = null
            throw e
        }
    }

    /** One step of pairing over plain HTTP, which the streamer must say went through. */
    private suspend fun step(
        name: String,
        vararg query: Pair<String, String>,
        call: Call = Call.Change,
    ): Answer {
        val answer =
            transport.get(
                "pair",
                listOf("devicename" to name, "updateState" to "1") + query,
                secure = false,
                call = call,
            )
        if (answer["paired"] != "1") throw MoonlightException("the host's streamer stopped pairing")
        return answer
    }

    private fun random(size: Int) = ByteArray(size).also(random::nextBytes)

    internal companion object {
        /** What the pairing [attempt] is called on the streamer: the host looks for it by this name. */
        fun deviceName(attempt: ULong) = "collie-" + attempt.toString(16).padStart(16, '0')

        private const val MIN_GENERATION = 7
        private const val SALT = 16
        private const val AES_KEY = 16
        private const val CHALLENGE = 16
        private const val SECRET = 16
        private const val HASH = 32
        private const val BLOCK = 16

        fun sha256(data: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(data)

        /**
         * AES-128 block by block, the input zero-padded to whole blocks, as GameStream does:
         * ECB is the pairing protocol's, not a choice.
         */
        @SuppressLint("GetInstance")
        fun aes(
            mode: Int,
            key: SecretKeySpec,
            data: ByteArray,
        ): ByteArray =
            Cipher.getInstance("AES/ECB/NoPadding").run {
                init(mode, key)
                doFinal(data.copyOf((data.size + BLOCK - 1) / BLOCK * BLOCK))
            }

        fun verify(
            cert: X509Certificate,
            data: ByteArray,
            signature: ByteArray,
        ): Boolean =
            Signature.getInstance("SHA256withRSA").run {
                initVerify(cert.publicKey)
                update(data)
                runCatching { verify(signature) }.getOrDefault(false)
            }

        fun certificate(hexPem: String): X509Certificate =
            try {
                CertificateFactory
                    .getInstance("X.509")
                    .generateCertificate(ByteArrayInputStream(unhex(hexPem))) as X509Certificate
            } catch (e: Exception) {
                throw MoonlightException("the host's streamer sent an unreadable certificate", e)
            }

        fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }

        fun unhex(text: String): ByteArray {
            if (text.length % 2 != 0) throw MoonlightException("the host's streamer sent odd hex")
            return ByteArray(text.length / 2) { i ->
                val high = Character.digit(text[2 * i], 16)
                val low = Character.digit(text[2 * i + 1], 16)
                if (high < 0 || low < 0) throw MoonlightException("the host's streamer sent bad hex")
                (high * 16 + low).toByte()
            }
        }
    }
}
