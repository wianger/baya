package dev.wianger.collie.app.licences

import android.content.Context
import dev.wianger.collie.R
import org.json.JSONArray
import org.json.JSONObject

/** Where a piece of software in the app comes from. */
internal enum class Origin { Native, Rust, Android, FontsAndIcons }

/**
 * A piece of software the app ships: its [license] as its makers state it,
 * where it lives, and the texts of its terms as indices into
 * [Licences.texts]; none when it ships no text of its own.
 */
internal data class Notice(
    val name: String,
    val version: String?,
    val license: String?,
    val url: String?,
    val texts: List<Int>,
)

/** Everything the app ships and its terms; each text once. */
internal class Licences(
    val sections: Map<Origin, List<Notice>>,
    val texts: List<String>,
    /** The app's own licence (GPL-3.0) and notice. */
    val own: List<Int>,
)

/** Texts kept once however many notices share them. */
internal class Texts {
    private val all = mutableListOf<String>()
    private val index = HashMap<String, Int>()

    fun add(text: String): Int = index.getOrPut(text.trim()) { all.add(text.trim()).let { all.size - 1 } }

    fun toList(): List<String> = all.toList()
}

/**
 * The Rust crates the app's library links, as `cargo xtask android-build`
 * lists them: `{crates: [{name, version, license, repository, texts}], texts}`.
 */
internal fun rustNotices(
    json: String,
    texts: Texts,
): List<Notice> {
    val root = JSONObject(json)
    val shipped = root.getJSONArray("texts").strings().map(texts::add)
    return root.getJSONArray("crates").objects().map { crate ->
        Notice(
            name = crate.getString("name"),
            version = crate.text("version"),
            license = crate.text("license"),
            url = crate.text("repository"),
            texts = crate.getJSONArray("texts").ints().map(shipped::get),
        )
    }
}

/**
 * The JVM libraries the app links, as the AboutLibraries Gradle plugin
 * lists them: `{libraries: [{name, artifactVersion, licenses, website,
 * scm}], licenses: {id: {name, spdxId, content}}}`.
 */
internal fun jvmNotices(
    json: String,
    texts: Texts,
): List<Notice> {
    val root = JSONObject(json)
    val terms = root.getJSONObject("licenses")
    return root.getJSONArray("libraries").objects().map { library ->
        val ids = library.optJSONArray("licenses")?.strings().orEmpty()
        val known = ids.mapNotNull { terms.optJSONObject(it) }
        Notice(
            name = library.text("name") ?: library.getString("uniqueId"),
            version = library.text("artifactVersion"),
            license = known.map { it.text("spdxId") ?: it.getString("name") }.ifEmpty { null }?.joinToString(" AND "),
            url = library.text("website") ?: library.optJSONObject("scm")?.text("url"),
            texts = known.mapNotNull { it.text("content") }.map(texts::add).distinct(),
        )
    }
}

/** What the app ships outside the Rust and JVM lists, with a text in the APK's assets. */
private class Bundled(
    val name: String,
    val license: String,
    val url: String,
    val asset: String,
)

private val NATIVE =
    listOf(
        Bundled(
            "moonlight-common-c",
            "GPL-3.0",
            "https://github.com/moonlight-stream/moonlight-common-c",
            "moonlight-common-c.txt",
        ),
        Bundled("enet", "MIT", "https://github.com/cgutman/enet", "enet.txt"),
        Bundled("nanors", "MIT", "https://github.com/sleepybishop/nanors", "nanors.txt"),
        Bundled("Opus", "BSD-3-Clause", "https://opus-codec.org", "opus.txt"),
        Bundled(
            "TF-PSA-Crypto",
            "Apache-2.0 OR GPL-2.0-or-later",
            "https://github.com/Mbed-TLS/TF-PSA-Crypto",
            "tf-psa-crypto.txt",
        ),
    )

private val FONTS_AND_ICONS =
    listOf(
        Bundled("Inter", "OFL-1.1", "https://github.com/rsms/inter", "inter.txt"),
        Bundled("JetBrains Mono", "OFL-1.1", "https://github.com/JetBrains/JetBrainsMono", "jetbrains-mono.txt"),
        Bundled("Symbols Nerd Font Mono", "MIT", "https://github.com/ryanoasis/nerd-fonts", "nerd-fonts.txt"),
        Bundled("Lucide", "ISC", "https://lucide.dev", "lucide.txt"),
    )

/** Reads every list and text the APK carries. Slow: off the main thread. */
internal fun loadLicences(context: Context): Licences {
    val assets = context.assets

    fun asset(name: String) = assets.open("licenses/$name").bufferedReader().use { it.readText() }
    val texts = Texts()
    val own = listOf("collie-license.txt", "collie-notice.txt").map { texts.add(asset(it)) }

    fun bundled(list: List<Bundled>) =
        list.map {
            Notice(it.name, null, it.license, it.url, listOf(texts.add(asset(it.asset))))
        }
    val jvm =
        context.resources
            .openRawResource(R.raw.aboutlibraries)
            .bufferedReader()
            .use { it.readText() }
    val sections =
        mapOf(
            Origin.Native to bundled(NATIVE),
            Origin.Rust to rustNotices(asset("rust.json"), texts),
            Origin.Android to jvmNotices(jvm, texts),
            Origin.FontsAndIcons to bundled(FONTS_AND_ICONS),
        ).mapValues { (_, notices) -> notices.sortedBy { it.name.lowercase() } }
    return Licences(sections, texts.toList(), own)
}

/** A list item's start: `-`, `*`, `•`, `1.`, `1)`, `a)` or `(a)`. */
private val ITEM = Regex("""^([-*•]|\(?([0-9]{1,3}|[a-zA-Z])[.)])\s""")

/**
 * [text] in paragraphs to fit any width: the lines a licence file wraps at
 * its own width are joined, while list items keep their own lines.
 */
internal fun reflow(text: String): List<String> =
    text
        .split(Regex("\n\\s*\n"))
        .map { paragraph ->
            paragraph
                .lines()
                .map { it.trim() }
                .filter { it.isNotEmpty() }
                .fold(mutableListOf<String>()) { lines, line ->
                    if (lines.isEmpty() ||
                        ITEM.containsMatchIn(line)
                    ) {
                        lines.add(line)
                    } else {
                        lines[lines.size - 1] += " $line"
                    }
                    lines
                }.joinToString("\n")
        }.filter { it.isNotEmpty() }

private fun JSONObject.text(key: String): String? = if (isNull(key)) null else optString(key).ifEmpty { null }

private fun JSONArray.strings() = (0 until length()).map(::getString)

private fun JSONArray.ints() = (0 until length()).map(::getInt)

private fun JSONArray.objects() = (0 until length()).map(::getJSONObject)
