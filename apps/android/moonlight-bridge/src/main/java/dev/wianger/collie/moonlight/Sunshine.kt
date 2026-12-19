package dev.wianger.collie.moonlight

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.w3c.dom.Element
import java.io.ByteArrayInputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URLEncoder
import java.security.cert.X509Certificate
import java.util.UUID
import java.util.concurrent.RejectedExecutionException
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLException
import javax.net.ssl.SSLSocketFactory
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

/**
 * Something about the host's streamer or the stream went wrong; [message]
 * says what, for the log. Its subclasses say what can be done about it;
 * every failure of this module's public calls is one of these.
 */
open class MoonlightException(
    message: String,
    cause: Throwable? = null,
) : Exception(message, cause)

/** The streamer said it is not paired with this phone, or is not the one paired with: that pairing is forgotten. */
class NotPaired(
    message: String,
    cause: Throwable? = null,
) : MoonlightException(message, cause)

/**
 * TLS to the streamer failed, and nothing says why: the pairing is kept,
 * as a network fault looks the same; pairing again is the person's to ask.
 */
class Unverified(
    cause: Throwable,
) : MoonlightException("the host's streamer could not be verified: ${cause.message}", cause)

/** The phone's key store would not give or use this phone's key. */
class KeystoreFailure(
    cause: Throwable,
) : MoonlightException("this phone's key store failed: ${cause.message}", cause)

/** The streamer could not be reached, or did not answer in time. */
class Unreachable(
    message: String,
    cause: Throwable? = null,
) : MoonlightException(message, cause)

/** The last stream on this phone has not let go yet. */
class Busy : MoonlightException("the last stream has not ended yet")

/** A stream could not be ended cleanly: no other may start until the app restarts. */
class Quarantined(
    why: String,
) : MoonlightException("the last stream could not be ended cleanly ($why): restart the app to stream again")

/** What a call to the streamer is: how long its answer may take, and whether it changes the streamer. */
internal enum class Call(
    val answerWithin: Duration,
    val changes: Boolean,
) {
    /** It only asks: serverinfo, applist. */
    Read(10.seconds, changes = false),

    /** A pairing step or unpairing. */
    Change(10.seconds, changes = true),

    /** Launching or cancelling a session, which the streamer sets up or takes down first. */
    Session(20.seconds, changes = true),

    /** Answered once the PIN is entered on the host; pairing as a whole has its own deadline. */
    Person(65.seconds, changes = true),
}

/** An app the streamer lists. */
internal data class App(
    val id: Int,
    val title: String,
)

/** A streamer's answer: its fields by tag, and the apps when it lists them. */
internal class Answer(
    private val fields: Map<String, String>,
    val apps: List<App>,
) {
    operator fun get(tag: String): String? = fields[tag]

    fun require(tag: String): String = fields[tag] ?: throw MoonlightException("the host's streamer left out <$tag>")

    companion object {
        /** Reads a streamer's XML, refusing it unless its root says 200. */
        fun parse(xml: String): Answer {
            val root =
                try {
                    DocumentBuilderFactory
                        .newInstance()
                        .newDocumentBuilder()
                        .parse(ByteArrayInputStream(xml.toByteArray()))
                        .documentElement
                } catch (e: Exception) {
                    throw MoonlightException("the host's streamer answered something unreadable", e)
                }
            val status = root.getAttribute("status_code")
            if (status != "200") {
                val message = root.getAttribute("status_message").ifEmpty { "status $status" }
                throw MoonlightException("the host's streamer refused: $message")
            }
            val fields = HashMap<String, String>()
            val apps = ArrayList<App>()
            for (child in root.elements()) {
                if (child.tagName == "App") {
                    val app = child.elements().associate { it.tagName to it.textContent.trim() }
                    val id = app["ID"]?.toIntOrNull() ?: continue
                    apps += App(id, app["AppTitle"].orEmpty())
                } else {
                    fields.putIfAbsent(child.tagName, child.textContent.trim())
                }
            }
            return Answer(fields, apps)
        }

        private fun Element.elements(): List<Element> =
            (0 until childNodes.length).mapNotNull { childNodes.item(it) as? Element }
    }
}

/** How requests reach the host's streamer. */
internal interface Transport {
    /**
     * GETs [path] with [query], over HTTPS pinned to the streamer's
     * certificate when [secure], else plain HTTP, as a [call] of its kind:
     * answered within its time, or [Unreachable].
     */
    suspend fun get(
        path: String,
        query: List<Pair<String, String>> = emptyList(),
        secure: Boolean = true,
        call: Call = Call.Read,
    ): Answer

    /** The streamer's certificate that HTTPS is pinned to, once known. */
    var serverCert: X509Certificate?
}

/** Sunshine's GameStream HTTP API at [address]: plain at [httpPort], HTTPS at the port it names. */
internal class HttpTransport(
    private val address: String,
    private val httpPort: Int,
    private val identity: ClientIdentity,
    private val uniqueId: String,
    override var serverCert: X509Certificate? = null,
) : Transport {
    private var httpsPort: Int? = null

    override suspend fun get(
        path: String,
        query: List<Pair<String, String>>,
        secure: Boolean,
        call: Call,
    ): Answer {
        val port = if (secure) httpsPort ?: learnHttpsPort() else httpPort
        val all = query + ("uniqueid" to uniqueId) + ("uuid" to UUID.randomUUID().toString())
        val encoded = all.joinToString("&") { (k, v) -> "$k=${URLEncoder.encode(v, Charsets.UTF_8)}" }
        val host = if (':' in address) "[$address]" else address
        val url = URI("${if (secure) "https" else "http"}://$host:$port/$path?$encoded").toURL()
        val connection = url.openConnection() as HttpURLConnection
        connection.connectTimeout = CONNECT_TIMEOUT_MS
        connection.readTimeout = call.answerWithin.inWholeMilliseconds.toInt()
        connection.useCaches = false
        // Sunshine serves a kept-alive HTTPS connection to the end and takes
        // no other meanwhile; one request per connection, closed after it.
        connection.setRequestProperty("Connection", "close")
        if (connection is HttpsURLConnection) {
            val pinned = serverCert ?: throw MoonlightException("the host's streamer is not paired")
            connection.sslSocketFactory = tls(pinned)
            // The pin is the whole check: the streamer's certificate names no host.
            connection.hostnameVerifier = HostnameVerifier { _, _ -> true }
        }
        val body = read(connection, call)
        return Answer.parse(body)
    }

    private suspend fun learnHttpsPort(): Int {
        val port =
            get("serverinfo", secure = false)["HttpsPort"]?.toIntOrNull()
                ?: throw MoonlightException("the host's streamer names no HTTPS port")
        httpsPort = port
        return port
    }

    private fun tls(pinned: X509Certificate): SSLSocketFactory {
        val context = SSLContext.getInstance("TLS")
        context.init(arrayOf(identity.keyManager()), arrayOf(PinnedTrust(pinned)), null)
        return context.socketFactory
    }

    /**
     * The body of a 200, read on an IO thread within the [call]'s time (the
     * socket's own timeouts bound each read, this the whole). Cancelled or
     * out of time, the connection is dropped; a call that changes the
     * streamer is then waited for a little, so it is over, or as good as,
     * before anything else asks. A request not yet begun never begins.
     */
    private suspend fun read(
        connection: HttpURLConnection,
        call: Call,
    ): String {
        val answer = CompletableDeferred<String>()
        val worker = CompletableDeferred<Unit>()
        try {
            Dispatchers.IO.asExecutor().execute {
                try {
                    if (!answer.isCompleted) answer.complete(exchange(connection))
                } catch (e: Throwable) {
                    answer.completeExceptionally(e)
                } finally {
                    worker.complete(Unit)
                }
            }
        } catch (e: RejectedExecutionException) {
            throw Unreachable("no thread to reach the host's streamer on", e)
        }
        return try {
            withTimeout(call.answerWithin + CONNECT_TIMEOUT) { answer.await() }
        } catch (e: CancellationException) {
            answer.cancel()
            Dispatchers.IO.asExecutor().execute(connection::disconnect)
            if (call.changes) withContext(NonCancellable) { withTimeoutOrNull(SETTLE) { worker.await() } }
            if (e is TimeoutCancellationException) throw Unreachable("the host's streamer did not answer in time", e)
            throw e
        } catch (e: Exception) {
            throw failure(e)
        }
    }

    private fun exchange(connection: HttpURLConnection): String =
        try {
            val code = connection.responseCode
            if (code != HttpURLConnection.HTTP_OK) {
                throw MoonlightException("the host's streamer answered HTTP $code")
            }
            connection.inputStream.use { it.readBytes().decodeToString() }
        } finally {
            connection.disconnect()
        }

    private companion object {
        val CONNECT_TIMEOUT = 5.seconds
        val CONNECT_TIMEOUT_MS = CONNECT_TIMEOUT.inWholeMilliseconds.toInt()

        /** How long a cancelled call that changes the streamer is waited for. */
        val SETTLE = 2.seconds
    }
}

/**
 * What a failed request to the streamer says: only the streamer's
 * certificate not being the pinned one says the pairing is wrong.
 */
internal fun failure(e: Exception): MoonlightException =
    when {
        e is MoonlightException -> e
        e is SSLException && generateSequence<Throwable>(e) { it.cause }.any { it is PinMismatch } ->
            NotPaired("the host's streamer is not the one paired with", e)
        e is SSLException -> Unverified(e)
        else -> Unreachable("the host's streamer cannot be reached: ${e.message}", e)
    }
