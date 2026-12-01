import java.io.File
import java.io.FileInputStream
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.URI
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.Properties

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android plugin.
    id("dev.flutter.flutter-gradle-plugin")
}

// Release signing comes from android/key.properties. Release builds refuse to
// run without it: a debug-signed APK cannot update an installed release, so
// silently producing one only moves the failure onto the phone.
val keystoreProperties = Properties().apply {
    val f = rootProject.file("key.properties")
    if (f.exists()) {
        FileInputStream(f).use { load(it) }
    }
}
val hasReleaseKeystore = keystoreProperties.getProperty("storeFile") != null

android {
    namespace = "dev.wianger.baya"
    // OkHttp 5 (Moonlight's HTTP to Sunshine) compiles against API 37.
    compileSdk = maxOf(flutter.compileSdkVersion, 37)
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        applicationId = "dev.wianger.baya"
        // The remote_pi_identity plugin needs API 34 (Block Store and
        // modern biometrics).
        minSdk = 34
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
        // Moonlight's core is built for 64-bit ARM only: Baya's phones (API
        // 34+) are, and its prebuilt OpenSSL and Opus are kept for it alone.
        externalNativeBuild {
            ndkBuild {
                abiFilters += listOf("arm64-v8a")
                arguments += listOf("APP_PLATFORM=android-34")
            }
        }
    }

    // BouncyCastle's jars each carry the same license files.
    packaging {
        resources {
            excludes += listOf("/META-INF/*.md", "/META-INF/versions/9/OSGI-INF/MANIFEST.MF")
        }
    }

    // Moonlight's streaming core (moonlight-common-c, GPL-3.0).
    externalNativeBuild {
        ndkBuild {
            path = file("src/main/jni/Android.mk")
        }
    }

    signingConfigs {
        if (hasReleaseKeystore) {
            create("release") {
                keyAlias = keystoreProperties.getProperty("keyAlias")
                keyPassword = keystoreProperties.getProperty("keyPassword")
                storeFile = rootProject.file(keystoreProperties.getProperty("storeFile"))
                storePassword = keystoreProperties.getProperty("storePassword")
            }
        }
    }

    buildTypes {
        release {
            if (hasReleaseKeystore) signingConfig = signingConfigs.getByName("release")
            isMinifyEnabled = true
            isShrinkResources = true
            ndk {
                abiFilters += listOf("arm64-v8a")
            }
            // Keeps what BouncyCastle and Moonlight's native core look up by name.
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }
}

gradle.taskGraph.whenReady {
    val buildsRelease = allTasks.any { it.project == project && it.name.contains("Release") }
    if (buildsRelease && !hasReleaseKeystore) {
        throw GradleException(
            "Release signing is not configured. Create android/key.properties " +
                "(see docs/development.md) or build with --debug."
        )
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}

dependencies {
    // Moonlight's pairing (certificates, AES) and its HTTP to Sunshine.
    implementation("org.bouncycastle:bcprov-jdk18on:1.85.2")
    implementation("org.bouncycastle:bcpkix-jdk18on:1.85")
    implementation("com.squareup.okhttp3:okhttp:5.5.1")
    // Rewrites H.264 SPS for Android decoders, as Moonlight does.
    implementation("org.jcodec:jcodec:0.2.5")
    testImplementation("junit:junit:4.13.2")
}

// Reproducible arm64-v8a static libraries for embedded Moonlight (built from
// official OpenSSL 4.0.2 & Opus 1.5.2 tarballs by scripts/build-moonlight-deps.sh
// and .github/workflows/moonlight-deps.yml). Kept out of git and verified by
// SHA-256 on download; set BAYA_MOONLIGHT_LOCAL_DEPS=1 to use locally compiled
// archives without overwriting them.
val moonlightDepsTag = "moonlight-deps-openssl-4.0.2-opus-1.5.2"
val moonlightDepsBaseUrl = "https://github.com/wianger/baya/releases/download/$moonlightDepsTag"
val moonlightStaticDeps = listOf(
    Triple(
        "libcrypto.a",
        file("src/main/jni/moonlight-core/openssl/arm64-v8a/libcrypto.a"),
        "48c3eb54d32f6f97bbfec6340d984ee7fc716136e8c1da34e6d064084e8370b9",
    ),
    Triple(
        "libopus.a",
        file("src/main/jni/moonlight-core/opus/arm64-v8a/libopus.a"),
        "e1bc427eca042260f15d1991b99597c34448f744fc30ce161c7052e444eaaf5a",
    ),
)

fun sha256Hex(target: File): String {
    val digest = MessageDigest.getInstance("SHA-256")
    target.inputStream().use { input ->
        val buf = ByteArray(64 * 1024)
        while (true) {
            val read = input.read(buf)
            if (read <= 0) break
            digest.update(buf, 0, read)
        }
    }
    return digest.digest().joinToString("") { "%02x".format(it) }
}

fun envHttpProxy(): Proxy {
    val raw = System.getenv("HTTPS_PROXY")
        ?: System.getenv("https_proxy")
        ?: System.getenv("HTTP_PROXY")
        ?: System.getenv("http_proxy")
        ?: return Proxy.NO_PROXY
    return runCatching {
        val uri = URI(if (raw.contains("://")) raw else "http://$raw")
        val host = uri.host ?: return Proxy.NO_PROXY
        val port = if (uri.port > 0) uri.port else 8080
        Proxy(Proxy.Type.HTTP, InetSocketAddress(host, port))
    }.getOrDefault(Proxy.NO_PROXY)
}

fun downloadFollowingRedirects(url: String, dest: File, proxy: Proxy) {
    var current = url
    repeat(8) {
        val conn = (URI(current).toURL().openConnection(proxy) as HttpURLConnection).apply {
            instanceFollowRedirects = false
            connectTimeout = 20_000
            readTimeout = 60_000
            setRequestProperty("User-Agent", "baya-gradle")
        }
        try {
            val code = conn.responseCode
            if (code in 300..399) {
                current = conn.getHeaderField("Location")
                    ?: throw GradleException("Redirect without Location header for $current")
                return@repeat
            }
            if (code != 200) {
                throw GradleException("Failed to download $current (HTTP $code)")
            }
            conn.inputStream.use { input ->
                dest.outputStream().use { output -> input.copyTo(output) }
            }
            return
        } finally {
            conn.disconnect()
        }
    }
    throw GradleException("Too many redirects downloading $url")
}

val ensureMoonlightDeps = tasks.register("ensureMoonlightDeps") {
    group = "build"
    description = "Ensures Moonlight prebuilt OpenSSL and Opus static libraries exist and match pinned SHA-256."
    outputs.files(moonlightStaticDeps.map { it.second })
    doLast {
        val keepLocal = System.getenv("BAYA_MOONLIGHT_LOCAL_DEPS") == "1"
        val proxy = envHttpProxy()
        for ((name, dest, expectedSha) in moonlightStaticDeps) {
            if (dest.isFile) {
                if (keepLocal || sha256Hex(dest).equals(expectedSha, ignoreCase = true)) {
                    continue
                }
            }
            dest.parentFile.mkdirs()
            val tmp = File(dest.parentFile, "$name.tmp")
            val url = "$moonlightDepsBaseUrl/$name"
            logger.lifecycle("Downloading $name from $url")
            downloadFollowingRedirects(url, tmp, proxy)
            val actualSha = sha256Hex(tmp)
            if (!actualSha.equals(expectedSha, ignoreCase = true)) {
                tmp.delete()
                throw GradleException(
                    "SHA-256 mismatch for $name: expected $expectedSha, got $actualSha"
                )
            }
            Files.move(tmp.toPath(), dest.toPath(), StandardCopyOption.REPLACE_EXISTING)
        }
    }
}

tasks.matching {
    it.name == "preBuild" ||
        it.name.startsWith("configureNdkBuild") ||
        it.name.startsWith("buildNdkBuild")
}.configureEach {
    dependsOn(ensureMoonlightDeps)
}

// Flutter 3.47's Gradle plugin checks only externalNativeBuild.cmake.path
// (omitting ndkBuild.path) and injects a synthetic flutter_tools CMakeLists.txt
// when Gradle is invoked directly (e.g. `./gradlew :app:testDebugUnitTest`),
// triggering AGP CXX1400. Strip only that synthetic cmake fallback during
// evaluation (before AGP locks externalNativeBuild).
android.externalNativeBuild.cmake.path?.let { cmakePath ->
    if (android.externalNativeBuild.ndkBuild.path != null &&
        cmakePath.path.contains("flutter_tools")
    ) {
        android.externalNativeBuild.cmake.path = null
    }
}
