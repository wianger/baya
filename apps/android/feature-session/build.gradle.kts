plugins {
    id("cockpit.android-library")
    id("cockpit.compose")
}

android {
    namespace = "dev.wianger.cockpit.feature.session"
}

dependencies {
    implementation(project(":core"))
}
