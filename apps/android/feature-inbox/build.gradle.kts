plugins {
    id("cockpit.android-library")
    id("cockpit.compose")
}

android {
    namespace = "dev.wianger.cockpit.feature.inbox"
}

dependencies {
    implementation(project(":core"))
}
