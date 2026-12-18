package dev.wianger.collie.moonlight

import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.security.KeyFactory
import java.security.MessageDigest
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.Signature
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.security.spec.PKCS8EncodedKeySpec
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.spec.SecretKeySpec

/** Pairing against a streamer that plays Sunshine's side of the protocol. */
class PairingTest {
    @Test
    fun theRightPinPairsAndPinsTheStreamer() =
        runBlocking {
            val streamer = FakeStreamer(pin = "0427")
            val cert = Pairing(streamer, client).pair("0427", ATTEMPT) { streamer.steps += "handed" }
            assertEquals(streamer.cert, cert)
            assertEquals(streamer.cert, streamer.serverCert)
            assertTrue(streamer.paired)
            // The host is heard after the streamer keeps the pairing, and
            // before it takes this device's certificate.
            assertEquals(
                listOf(
                    "getservercert",
                    "clientchallenge",
                    "serverchallengeresp",
                    "clientpairingsecret",
                    "handed",
                    "pairchallenge",
                ),
                streamer.steps,
            )
            assertEquals(setOf("collie-00000000000000ab"), streamer.names)
        }

    @Test
    fun aWrongPinIsToldAndLeftToTheHost() {
        val streamer = FakeStreamer(pin = "0427")
        assertThrows(WrongPin::class.java) { runBlocking { Pairing(streamer, client).pair("9999", ATTEMPT) {} } }
        assertNull(streamer.serverCert)
        assertEquals(listOf("getservercert", "clientchallenge", "serverchallengeresp"), streamer.steps)
    }

    @Test
    fun aHostThatRefusesEndsThePairingBeforeTheStreamerTakesIt() {
        val streamer = FakeStreamer(pin = "0427")
        val error =
            assertThrows(MoonlightException::class.java) {
                runBlocking { Pairing(streamer, client).pair("0427", ATTEMPT) { throw MoonlightException("refused") } }
            }
        assertEquals("refused", error.message)
        assertNull(streamer.serverCert)
        assertEquals("clientpairingsecret", streamer.steps.last())
    }

    @Test
    fun anImpostorsSignatureIsRefused() {
        val streamer = FakeStreamer(pin = "0427", signWith = load("client.key"))
        val error =
            assertThrows(
                MoonlightException::class.java,
            ) { runBlocking { Pairing(streamer, client).pair("0427", ATTEMPT) {} } }
        assertEquals("the host's streamer did not sign as its certificate says", error.message)
        assertNull(streamer.serverCert)
    }

    @Test
    fun anOldStreamerIsNotPairedWith() {
        val streamer = FakeStreamer(pin = "0427", version = "6.0.0.0")
        val error =
            assertThrows(
                MoonlightException::class.java,
            ) { runBlocking { Pairing(streamer, client).pair("0427", ATTEMPT) {} } }
        assertEquals("the host's streamer is too old to pair with (6.0.0.0)", error.message)
    }

    @Test
    fun aStreamerPairingWithAnotherDeviceSaysSo() {
        val streamer = FakeStreamer(pin = "0427", busy = true)
        val error =
            assertThrows(
                MoonlightException::class.java,
            ) { runBlocking { Pairing(streamer, client).pair("0427", ATTEMPT) {} } }
        assertEquals("another device is pairing with the host's streamer", error.message)
    }

    @Test
    fun hexRoundTrips() {
        val bytes = ByteArray(256) { it.toByte() }
        assertArrayEquals(bytes, Pairing.unhex(Pairing.hex(bytes)))
        assertArrayEquals(bytes, Pairing.unhex(Pairing.hex(bytes).uppercase()))
        assertThrows(MoonlightException::class.java) { Pairing.unhex("0g") }
        assertThrows(MoonlightException::class.java) { Pairing.unhex("abc") }
    }

    private val client =
        object : ClientIdentity {
            override val certificate = certificate("client.pem")
            override val privateKey = load("client.key")
        }

    /**
     * Sunshine's side of pairing, with [pin] entered on the host; it signs
     * its secret with [signWith], its own key unless an impostor's.
     */
    private class FakeStreamer(
        private val pin: String,
        private val version: String = "7.1.431.-1",
        private val busy: Boolean = false,
        private val signWith: PrivateKey = load("server.key"),
    ) : Transport {
        val cert = certificate("server.pem")
        override var serverCert: X509Certificate? = null
        var paired = false
        val steps = mutableListOf<String>()
        val names = mutableSetOf<String>()

        private val random = SecureRandom()
        private lateinit var key: SecretKeySpec
        private lateinit var clientCert: X509Certificate
        private val serverChallenge = ByteArray(16).also(random::nextBytes)
        private val serverSecret = ByteArray(16).also(random::nextBytes)
        private lateinit var clientHash: ByteArray

        override suspend fun get(
            path: String,
            query: List<Pair<String, String>>,
            secure: Boolean,
            call: Call,
        ): Answer {
            val q = query.toMap()
            return when {
                path == "serverinfo" -> answer("appversion" to version, "HttpsPort" to "27335")
                path != "pair" -> error("unexpected $path")
                else -> pair(q, secure, call)
            }
        }

        private fun pair(
            q: Map<String, String>,
            secure: Boolean,
            call: Call,
        ): Answer {
            names += q.getValue("devicename")
            steps += q["phrase"] ?: q.keys.first { it != "devicename" && it != "updateState" }
            return when {
                q["phrase"] == "getservercert" -> {
                    assertEquals(Call.Person, call)
                    key = SecretKeySpec(sha256(Pairing.unhex(q.getValue("salt")) + pin.toByteArray()).copyOf(16), "AES")
                    clientCert = certificate(Pairing.unhex(q.getValue("clientcert")))
                    if (busy) {
                        answer(
                            "paired" to "1",
                        )
                    } else {
                        answer("paired" to "1", "plaincert" to Pairing.hex(PEM(cert)))
                    }
                }
                "clientchallenge" in q -> {
                    val challenge = aes(Cipher.DECRYPT_MODE, Pairing.unhex(q.getValue("clientchallenge")))
                    val response = sha256(challenge + cert.signature + serverSecret)
                    answer(
                        "paired" to "1",
                        "challengeresponse" to Pairing.hex(aes(Cipher.ENCRYPT_MODE, response + serverChallenge)),
                    )
                }
                "serverchallengeresp" in q -> {
                    clientHash = aes(Cipher.DECRYPT_MODE, Pairing.unhex(q.getValue("serverchallengeresp")))
                    val signature =
                        Signature.getInstance("SHA256withRSA").run {
                            initSign(signWith)
                            update(serverSecret)
                            sign()
                        }
                    answer("paired" to "1", "pairingsecret" to Pairing.hex(serverSecret + signature))
                }
                "clientpairingsecret" in q -> {
                    val sent = Pairing.unhex(q.getValue("clientpairingsecret"))
                    val clientSecret = sent.copyOf(16)
                    val signed = Pairing.verify(clientCert, clientSecret, sent.copyOfRange(16, sent.size))
                    val knows =
                        MessageDigest.isEqual(
                            sha256(serverChallenge + clientCert.signature + clientSecret),
                            clientHash,
                        )
                    paired = signed && knows
                    answer("paired" to if (paired) "1" else "0")
                }
                q["phrase"] == "pairchallenge" -> {
                    assertTrue(secure)
                    assertEquals(cert, serverCert)
                    answer("paired" to if (paired) "1" else "0")
                }
                else -> error("unexpected $q")
            }
        }

        private fun aes(
            mode: Int,
            data: ByteArray,
        ) = Cipher.getInstance("AES/ECB/NoPadding").run {
            init(mode, key)
            doFinal(data)
        }

        private fun answer(vararg fields: Pair<String, String>) =
            Answer.parse(
                "<root status_code=\"200\">" + fields.joinToString("") { (k, v) -> "<$k>$v</$k>" } + "</root>",
            )
    }

    private companion object {
        val ATTEMPT = 0xabUL

        fun resource(name: String) = PairingTest::class.java.getResource("/$name")!!.readBytes()

        fun certificate(name: String) = certificate(resource(name))

        fun certificate(bytes: ByteArray) =
            CertificateFactory.getInstance("X.509").generateCertificate(bytes.inputStream()) as X509Certificate

        @Suppress("FunctionName")
        fun PEM(cert: X509Certificate) =
            (
                "-----BEGIN CERTIFICATE-----\n" +
                    Base64.getMimeEncoder(64, "\n".toByteArray()).encodeToString(cert.encoded) +
                    "\n-----END CERTIFICATE-----\n"
            ).toByteArray()

        fun load(name: String): PrivateKey {
            val body =
                resource(name)
                    .decodeToString()
                    .lines()
                    .filterNot { it.startsWith("-----") }
                    .joinToString("")
            return KeyFactory.getInstance("RSA").generatePrivate(PKCS8EncodedKeySpec(Base64.getDecoder().decode(body)))
        }

        fun sha256(data: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(data)
    }
}
