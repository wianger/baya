plugins {
    id("cockpit.android-application")
    id("cockpit.compose")
}

android {
    namespace = "dev.wianger.cockpit"
    defaultConfig {
        applicationId = "dev.wianger.cockpit"
        versionCode = 1
        versionName = "0.1.0"
    }
}

dependencies {
    implementation(project(":core"))
    implementation(project(":ui"))
    implementation(project(":feature-inbox"))
    implementation(project(":feature-session"))
    implementation(project(":feature-terminal"))
    implementation(project(":feature-screen"))
    implementation(project(":feature-hosts"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.navigation.compose)
}
