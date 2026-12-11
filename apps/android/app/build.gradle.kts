plugins {
    id("collie.android-application")
    id("collie.compose")
    alias(libs.plugins.aboutlibraries)
}

// One version for all of Collie: the workspace's, in Cargo.toml. The phone
// and the host refuse each other's schema unless it matches (Hello), so they
// come from one release, and the APK says the version the host programs say.
val collieVersion: Triple<Int, Int, Int> =
    rootDir
        .resolve("../../Cargo.toml")
        .readLines()
        .dropWhile { it.trim() != "[workspace.package]" }
        .firstNotNullOfOrNull { Regex("""^version = "(\d+)\.(\d+)\.(\d+)"$""").find(it.trim()) }
        ?.destructured
        ?.let { (major, minor, patch) -> Triple(major.toInt(), minor.toInt(), patch.toInt()) }
        ?: throw GradleException("Cargo.toml has no [workspace.package] version x.y.z")

// A release is signed with the release key, given by the environment (the
// release workflow writes it from repository secrets); without it a release
// build fails instead of producing an unsigned or debug-signed APK.
val releaseKey: Map<String, String>? =
    listOf("COLLIE_KEYSTORE", "COLLIE_KEYSTORE_PASSWORD", "COLLIE_KEY_ALIAS", "COLLIE_KEY_PASSWORD")
        .associateWith { System.getenv(it).orEmpty() }
        .takeIf { key -> key.values.all { it.isNotEmpty() } }

android {
    namespace = "dev.wianger.collie"
    defaultConfig {
        applicationId = "dev.wianger.collie"
        val (major, minor, patch) = collieVersion
        require(minor < 1000 && patch < 1000) { "versionCode leaves three digits each to minor and patch" }
        versionCode = major * 1_000_000 + minor * 1_000 + patch
        versionName = "$major.$minor.$patch"
    }
    signingConfigs {
        if (releaseKey != null) {
            create("release") {
                storeFile = file(releaseKey.getValue("COLLIE_KEYSTORE"))
                storePassword = releaseKey.getValue("COLLIE_KEYSTORE_PASSWORD")
                keyAlias = releaseKey.getValue("COLLIE_KEY_ALIAS")
                keyPassword = releaseKey.getValue("COLLIE_KEY_PASSWORD")
            }
        }
    }
    buildTypes {
        release {
            // UniFFI reaches the Rust core through JNA by reflection; R8
            // would need rules for all of it, for little gain in size.
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release")
        }
        // As a release runs, signed with the debug key: for measuring
        // frames on a phone, installed over a debug build.
        create("benchmark") {
            initWith(getByName("release"))
            signingConfig = signingConfigs.getByName("debug")
            matchingFallbacks += "release"
        }
    }
}

// The app's own licence and notice, for its licences screen.
android.sourceSets
    .getByName("main")
    .assets.directories
    .add("build/generated/licences")
// The licences test reads the APK's real assets and lists.
android.testOptions.unitTests.isIncludeAndroidResources = true

val licenceTexts =
    tasks.register<Sync>("licenceTexts") {
        from(rootDir.resolve("LICENSE")) { rename { "collie-license.txt" } }
        from(rootDir.resolve("NOTICE")) { rename { "collie-notice.txt" } }
        into(layout.buildDirectory.dir("generated/licences/licenses"))
    }

tasks.named("preBuild") { dependsOn(licenceTexts) }

tasks.matching { it.name == "preReleaseBuild" }.configureEach {
    // A plain value: the configuration cache cannot keep the script itself.
    val missing = releaseKey == null
    doFirst {
        if (missing) {
            throw GradleException(
                "A release needs the release key: set COLLIE_KEYSTORE, COLLIE_KEYSTORE_PASSWORD, " +
                    "COLLIE_KEY_ALIAS and COLLIE_KEY_PASSWORD",
            )
        }
    }
}

dependencies {
    implementation(project(":core"))
    implementation(project(":ui"))
    implementation(project(":feature-inbox"))
    implementation(project(":feature-session"))
    implementation(project(":feature-terminal"))
    implementation(project(":feature-screen"))
    implementation(project(":feature-hosts"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.navigation.compose)
    testImplementation(libs.junit)
    testImplementation(libs.robolectric)
}
