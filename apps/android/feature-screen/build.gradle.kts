plugins {
    id("collie.android-library")
    id("collie.compose")
}

android {
    namespace = "dev.wianger.collie.feature.screen"
}

dependencies {
    implementation(project(":core"))
    implementation(project(":ui"))
    implementation(project(":moonlight-bridge"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    testImplementation(libs.junit)
}
