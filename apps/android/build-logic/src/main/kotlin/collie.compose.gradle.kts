// Compose for an Android module that already applied a collie.android-* plugin.
plugins {
    id("org.jetbrains.kotlin.plugin.compose")
}

private val libs = extensions.getByType<VersionCatalogsExtension>().named("libs")

extensions.configure<com.android.build.api.dsl.CommonExtension> {
    buildFeatures.compose = true
}

// `-Pcollie.composeReports` writes which composables skip and which
// parameters are stable to build/compose, for checking a recomposition change.
if (providers.gradleProperty("collie.composeReports").isPresent) {
    composeCompiler {
        reportsDestination = layout.buildDirectory.dir("compose")
        metricsDestination = layout.buildDirectory.dir("compose")
    }
}

dependencies {
    "implementation"(platform(libs.findLibrary("compose-bom").get()))
    "implementation"(libs.findLibrary("compose-material3").get())
    "implementation"(libs.findLibrary("compose-ui").get())
    "implementation"(libs.findLibrary("compose-ui-tooling-preview").get())
    "debugImplementation"(libs.findLibrary("compose-ui-tooling").get())
}
