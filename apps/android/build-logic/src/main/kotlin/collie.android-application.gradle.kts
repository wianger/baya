// Android application modules: SDK levels, Java target, ktlint.
plugins {
    id("com.android.application")
    id("org.jlleitschuh.gradle.ktlint")
}

android {
    compileSdk {
        version = release(CollieSdk.COMPILE) { minorApiLevel = CollieSdk.COMPILE_MINOR }
    }
    defaultConfig {
        minSdk = CollieSdk.MIN
        targetSdk = CollieSdk.TARGET
    }
    compileOptions {
        sourceCompatibility = CollieSdk.JAVA
        targetCompatibility = CollieSdk.JAVA
    }
}

tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompilationTask<*>>().configureEach {
    compilerOptions.allWarningsAsErrors.set(true)
}
