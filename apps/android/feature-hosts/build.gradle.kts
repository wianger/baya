plugins {
    id("collie.android-library")
    id("collie.compose")
}

android {
    namespace = "dev.wianger.collie.feature.hosts"
}

dependencies {
    implementation(project(":core"))
    implementation(project(":ui"))
    implementation(libs.androidx.lifecycle.runtime.compose)
}
