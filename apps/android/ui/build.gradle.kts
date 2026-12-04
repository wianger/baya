// The design system: tokens, type (Inter, JetBrains Mono) and the shared
// building blocks every feature draws with. No data, no I/O.
plugins {
    id("cockpit.android-library")
    id("cockpit.compose")
}

android {
    namespace = "dev.wianger.cockpit.ui"
}

dependencies {
    implementation(libs.commonmark)
    implementation(libs.commonmark.ext.gfm.tables)
    implementation(libs.commonmark.ext.gfm.strikethrough)
}
