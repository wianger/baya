// Every Android library module: SDK levels, Java target, ktlint.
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
}

tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompilationTask<*>>().configureEach {
    compilerOptions.allWarningsAsErrors.set(true)
}
