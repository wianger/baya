// Moonlight's streaming core (GPL-3.0) and the Kotlin around it live here
// only; :feature-screen is its sole user. The C side is built from source by
// CMake with the repository's pinned NDK (src/main/cpp).
plugins {
    id("cockpit.android-library")
}

android {
    namespace = "dev.wianger.cockpit.moonlight"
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
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.kotlinx.coroutines.android)
    testImplementation(libs.junit)
}
