// Every Android library module: SDK levels, Java target, ktlint.
plugins {
    id("com.android.library")
    id("org.jlleitschuh.gradle.ktlint")
}

android {
    compileSdk {
        version = release(CockpitSdk.COMPILE) { minorApiLevel = CockpitSdk.COMPILE_MINOR }
    }
    defaultConfig {
        minSdk = CockpitSdk.MIN
    }
    compileOptions {
        sourceCompatibility = CockpitSdk.JAVA
        targetCompatibility = CockpitSdk.JAVA
    }
}

tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompilationTask<*>>().configureEach {
    compilerOptions.allWarningsAsErrors.set(true)
}
