// Wraps the FFI surface in Kotlin types and StateFlow; the only module that
// talks to :ffi. Also owns pushes: FCM, notifications and the worker that
// decides approvals from the lock screen.
plugins {
    id("cockpit.android-library")
}

/** A `cockpit.firebase.<name>` Gradle property as a Java string literal; empty when unset. */
fun firebase(name: String): String {
    val value = providers.gradleProperty("cockpit.firebase.$name").orNull.orEmpty()
    require(value.none { it == '"' || it == '\\' }) { "cockpit.firebase.$name holds a quote or backslash" }
    return "\"$value\""
}

android {
    namespace = "dev.wianger.cockpit.core"
    buildFeatures.buildConfig = true
    defaultConfig {
        buildConfigField("String", "FIREBASE_PROJECT_ID", firebase("projectId"))
        buildConfigField("String", "FIREBASE_APP_ID", firebase("appId"))
        buildConfigField("String", "FIREBASE_API_KEY", firebase("apiKey"))
        buildConfigField("String", "FIREBASE_SENDER_ID", firebase("senderId"))
    }
}

dependencies {
    implementation(project(":ffi"))
    api(libs.kotlinx.coroutines.android)
    implementation(libs.androidx.core.ktx)
    implementation(libs.firebase.messaging)
    implementation(libs.androidx.work.runtime.ktx)
    implementation(libs.androidx.lifecycle.process)
    testImplementation(libs.junit)
}
