plugins {
    id("cockpit.android-library")
    id("cockpit.compose")
}

android {
    namespace = "dev.wianger.cockpit.feature.screen"
}

dependencies {
    implementation(project(":core"))
    implementation(project(":moonlight-bridge"))
}
