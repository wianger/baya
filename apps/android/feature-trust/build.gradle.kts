plugins {
    id("cockpit.android-library")
    id("cockpit.compose")
}

android {
    namespace = "dev.wianger.cockpit.feature.trust"
}

dependencies {
    implementation(project(":core"))
    implementation(libs.androidx.lifecycle.runtime.compose)
}
