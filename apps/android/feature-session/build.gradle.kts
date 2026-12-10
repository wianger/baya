plugins {
    id("collie.android-library")
    id("collie.compose")
}

android {
    namespace = "dev.wianger.collie.feature.session"
}

dependencies {
    implementation(project(":core"))
    implementation(project(":ui"))
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.activity.compose)
    testImplementation(libs.junit)
}
