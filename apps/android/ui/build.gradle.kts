// The design system: tokens, type (Inter, JetBrains Mono) and the shared
// building blocks every feature draws with. No data, no I/O.
plugins {
    id("collie.android-library")
    id("collie.compose")
}

android {
    namespace = "dev.wianger.collie.ui"
}

dependencies {
    implementation(libs.commonmark)
    implementation(libs.commonmark.ext.gfm.tables)
    implementation(libs.commonmark.ext.gfm.strikethrough)
    implementation(libs.kotlinx.coroutines.android)
}
