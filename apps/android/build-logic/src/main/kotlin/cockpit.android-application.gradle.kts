// Android application modules: SDK levels, Java target, ktlint.
plugins {
    id("com.android.application")
    id("org.jlleitschuh.gradle.ktlint")
}

android {
    compileSdk {
        version = release(CockpitSdk.COMPILE) { minorApiLevel = CockpitSdk.COMPILE_MINOR }
    }
    defaultConfig {
        minSdk = CockpitSdk.MIN
        targetSdk = CockpitSdk.TARGET
    }
    compileOptions {
        sourceCompatibility = CockpitSdk.JAVA
        targetCompatibility = CockpitSdk.JAVA
    }
}

tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompilationTask<*>>().configureEach {
    compilerOptions.allWarningsAsErrors.set(true)
}
