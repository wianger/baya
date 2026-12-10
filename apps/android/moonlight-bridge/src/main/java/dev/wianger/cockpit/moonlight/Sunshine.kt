package dev.wianger.cockpit.moonlight

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.suspendCancellableCoroutine
import org.w3c.dom.Element
import java.io.ByteArrayInputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URLEncoder
import java.security.cert.X509Certificate
import java.util.UUID
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLException
import javax.net.ssl.SSLSocketFactory
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/** Something about the host's streamer or the stream went wrong; [message] says what. */
open class MoonlightException(
    message: String,
    cause: Throwable? = null,
) : Exception(message, cause)

/** TLS to the streamer failed: it is not the host paired with, or does not know this phone. */
internal class Untrusted(
    cause: Throwable,
) : MoonlightException("the host's streamer and this phone do not trust each other", cause)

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
     * certificate when [secure], else plain HTTP. With [waitForPerson] it
     * may take as long as someone takes to act on the host.
     */
    suspend fun get(
        path: String,
        query: List<Pair<String, String>> = emptyList(),
        secure: Boolean = true,
        waitForPerson: Boolean = false,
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
        waitForPerson: Boolean,
    ): Answer {
        val port = if (secure) httpsPort ?: learnHttpsPort() else httpPort
        val all = query + ("uniqueid" to uniqueId) + ("uuid" to UUID.randomUUID().toString())
        val encoded = all.joinToString("&") { (k, v) -> "$k=${URLEncoder.encode(v, Charsets.UTF_8)}" }
        val host = if (':' in address) "[$address]" else address
        val url = URI("${if (secure) "https" else "http"}://$host:$port/$path?$encoded").toURL()
        val connection = url.openConnection() as HttpURLConnection
        connection.connectTimeout = CONNECT_TIMEOUT_MS
        connection.readTimeout = if (waitForPerson) 0 else READ_TIMEOUT_MS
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
        val body = read(connection)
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

    /** The body of a 200, read off the calling coroutine; cancelling it drops the connection. */
    private suspend fun read(connection: HttpURLConnection): String =
        suspendCancellableCoroutine { continuation ->
            continuation.invokeOnCancellation { connection.disconnect() }
            Dispatchers.IO.asExecutor().execute {
                val result =
                    runCatching {
                        try {
                            val code = connection.responseCode
                            if (code != HttpURLConnection.HTTP_OK) {
                                throw MoonlightException("the host's streamer answered HTTP $code")
                            }
                            connection.inputStream.use { it.readBytes().decodeToString() }
                        } finally {
                            connection.disconnect()
                        }
                    }
                result.fold(
                    onSuccess = { continuation.resume(it) },
                    onFailure = { e ->
                        continuation.resumeWithException(
                            when (e) {
                                is MoonlightException -> e
                                is SSLException -> Untrusted(e)
                                else -> MoonlightException("the host's streamer cannot be reached: ${e.message}", e)
                            },
                        )
                    },
                )
            }
        }

    private companion object {
        const val CONNECT_TIMEOUT_MS = 5_000
        const val READ_TIMEOUT_MS = 10_000
    }
}
