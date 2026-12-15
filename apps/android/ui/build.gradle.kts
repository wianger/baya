// The design system: tokens, type (Inter, JetBrains Mono) and the shared
// building blocks every feature draws with. No data, no I/O.
plugins {
    id("collie.android-library")
    id("collie.compose")
}

android {
    namespace = "dev.wianger.collie.ui"
    // Robolectric draws the components on the JVM, with the module's resources.
    testOptions.unitTests.isIncludeAndroidResources = true
}

dependencies {
    implementation(libs.commonmark)
    implementation(libs.commonmark.ext.gfm.tables)
    implementation(libs.commonmark.ext.gfm.strikethrough)
    implementation(libs.commonmark.ext.autolink)
    implementation(libs.commonmark.ext.task.list.items)
    implementation(libs.kotlinx.coroutines.android)
    testImplementation(libs.junit)
    testImplementation(libs.robolectric)
    testImplementation(platform(libs.compose.bom))
    testImplementation(libs.compose.ui.test.junit4)
    debugImplementation(libs.compose.ui.test.manifest)
}

// -Pcollie.shots=<dir> saves what the layout tests drew, to look at.
tasks.withType<Test>().configureEach {
    providers.gradleProperty("collie.shots").orNull?.let { systemProperty("collie.shots", it) }
    // Shared with the desktop's Markdown tests.
    val paths = rootProject.layout.projectDirectory.file("../../contracts/markdown-paths.txt")
    inputs.file(paths)
    systemProperty("collie.markdownPaths", paths.asFile.path)
}
