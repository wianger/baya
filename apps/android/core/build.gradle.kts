// Wraps the FFI surface in Kotlin types and StateFlow; the only module that
// talks to :ffi. Also owns what runs while the app is away: the service
// that keeps the links up, notifications and the worker that decides
// approvals from the lock screen.
plugins {
    id("cockpit.android-library")
}

android {
    namespace = "dev.wianger.cockpit.core"
}

dependencies {
    implementation(project(":ffi"))
    api(libs.kotlinx.coroutines.android)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.work.runtime.ktx)
    implementation(libs.androidx.lifecycle.process)
    testImplementation(libs.junit)
}
