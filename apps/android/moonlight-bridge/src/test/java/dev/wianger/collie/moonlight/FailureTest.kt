package dev.wianger.collie.moonlight

import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.SocketTimeoutException
import javax.net.ssl.SSLHandshakeException

/** A pairing is forgotten on proof only: what each failure of a request says. */
class FailureTest {
    @Test
    fun anotherCertificateIsNotPaired() {
        val handshake = SSLHandshakeException("bad certificate").apply { initCause(PinMismatch()) }
        assertTrue(failure(handshake) is NotPaired)
    }

    @Test
    fun aTlsFailureWithoutProofKeepsThePairing() {
        assertTrue(failure(SSLHandshakeException("connection reset")) is Unverified)
        val wrapped = SSLHandshakeException("handshake").apply { initCause(SocketTimeoutException("read")) }
        assertTrue(failure(wrapped) is Unverified)
    }

    @Test
    fun aNetworkFaultIsUnreachable() {
        assertTrue(failure(SocketTimeoutException("read timed out")) is Unreachable)
    }

    @Test
    fun theStreamersOwnRefusalIsKept() {
        val refused = MoonlightException("the host's streamer refused: busy")
        assertSame(refused, failure(refused))
    }
}
