// Every Android library module: SDK levels, Java target, ktlint, lint.
plugins {
    id("com.android.library")
    id("org.jlleitschuh.gradle.ktlint")
}

android {
    compileSdk {
        version = release(CollieSdk.COMPILE) { minorApiLevel = CollieSdk.COMPILE_MINOR }
    }
    defaultConfig {
        minSdk = CollieSdk.MIN
    }
    compileOptions {
        sourceCompatibility = CollieSdk.JAVA
        targetCompatibility = CollieSdk.JAVA
    }
    lint {
        // A finding is fixed or suppressed where it is, with the reason.
        warningsAsErrors = true
        abortOnError = true
        // Whether a newer library is out changes by the day, not with the
        // code: dependency upgrades are their own work.
        disable += setOf("GradleDependency", "NewerVersionAvailable", "AndroidGradlePluginVersion")
    }
}

tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompilationTask<*>>().configureEach {
    compilerOptions.allWarningsAsErrors.set(true)
}
