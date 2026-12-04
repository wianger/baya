plugins {
    id("cockpit.android-library")
    id("cockpit.compose")
}

android {
    namespace = "dev.wianger.cockpit.feature.hosts"
}

dependencies {
    implementation(project(":core"))
    implementation(project(":ui"))
    implementation(libs.androidx.lifecycle.runtime.compose)
}
