plugins {
    id("cockpit.android-application")
    id("cockpit.compose")
}

// One version for all of Cockpit: the workspace's, in Cargo.toml. The phone
// and the host refuse each other's schema unless it matches (Hello), so they
// come from one release, and the APK says the version the host programs say.
val cockpitVersion: Triple<Int, Int, Int> =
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
    listOf("COCKPIT_KEYSTORE", "COCKPIT_KEYSTORE_PASSWORD", "COCKPIT_KEY_ALIAS", "COCKPIT_KEY_PASSWORD")
        .associateWith { System.getenv(it).orEmpty() }
        .takeIf { key -> key.values.all { it.isNotEmpty() } }

android {
    namespace = "dev.wianger.cockpit"
    defaultConfig {
        applicationId = "dev.wianger.cockpit"
        val (major, minor, patch) = cockpitVersion
        require(minor < 1000 && patch < 1000) { "versionCode leaves three digits each to minor and patch" }
        versionCode = major * 1_000_000 + minor * 1_000 + patch
        versionName = "$major.$minor.$patch"
    }
    signingConfigs {
        if (releaseKey != null) {
            create("release") {
                storeFile = file(releaseKey.getValue("COCKPIT_KEYSTORE"))
                storePassword = releaseKey.getValue("COCKPIT_KEYSTORE_PASSWORD")
                keyAlias = releaseKey.getValue("COCKPIT_KEY_ALIAS")
                keyPassword = releaseKey.getValue("COCKPIT_KEY_PASSWORD")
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
    }
}

tasks.matching { it.name == "preReleaseBuild" }.configureEach {
    // A plain value: the configuration cache cannot keep the script itself.
    val missing = releaseKey == null
    doFirst {
        if (missing) {
            throw GradleException(
                "A release needs the release key: set COCKPIT_KEYSTORE, COCKPIT_KEYSTORE_PASSWORD, " +
                    "COCKPIT_KEY_ALIAS and COCKPIT_KEY_PASSWORD",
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
}
