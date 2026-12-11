// Moonlight's streaming core (GPL-3.0) and the Kotlin around it live here
// only; :feature-screen is its sole user. The C side is built from source by
// CMake with the repository's pinned NDK (src/main/cpp).
plugins {
    id("collie.android-library")
}

android {
    namespace = "dev.wianger.collie.moonlight"
    ndkVersion = rootDir.resolve("../../.ndk-version").readText().trim()
    defaultConfig {
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
        externalNativeBuild { cmake { arguments += "-DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON" } }
    }
    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
            version = "4.1.2"
        }
    }
    // Licence texts for the app's licences screen: Opus and TF-PSA-Crypto,
    // fetched at pinned hashes, are kept in src/main/assets; moonlight-common-c's,
    // enet's and nanors' are copied from their vendored sources.
    sourceSets
        .getByName("main")
        .assets.directories
        .add("build/generated/licences")
}

val licenceTexts =
    tasks.register<Sync>("licenceTexts") {
        from("src/main/cpp/moonlight-common-c/LICENSE.txt") { rename { "moonlight-common-c.txt" } }
        from("src/main/cpp/moonlight-common-c/enet/LICENSE") { rename { "enet.txt" } }
        from("src/main/cpp/moonlight-common-c/nanors/LICENSE") { rename { "nanors.txt" } }
        into(layout.buildDirectory.dir("generated/licences/licenses"))
    }

tasks.named("preBuild") { dependsOn(licenceTexts) }

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.kotlinx.coroutines.android)
    testImplementation(libs.junit)
}
