// Wraps the FFI surface in Kotlin types and StateFlow; the only module that
// talks to :ffi.
plugins {
    id("cockpit.android-library")
}

android {
    namespace = "dev.wianger.cockpit.core"
}

dependencies {
    implementation(project(":ffi"))
    api(libs.kotlinx.coroutines.android)
}
