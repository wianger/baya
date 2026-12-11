// UniFFI bindings, the mobile-ffi shared libraries and the licences of the
// Rust crates they link, all produced by `cargo xtask android-build` into
// generated/. Gradle never runs cargo.
plugins {
    id("collie.android-library")
}

android {
    namespace = "dev.wianger.collie.ffi"
    sourceSets.getByName("main") {
        kotlin.directories.add("generated/kotlin")
        jniLibs.directories.add("generated/jniLibs")
        assets.directories.add("generated/assets")
    }
}

ktlint {
    filter {
        exclude { it.file.path.contains("${File.separator}generated${File.separator}") }
    }
}

dependencies {
    api(libs.jna) { artifact { type = "aar" } }
}

val verifyRustBindings =
    tasks.register("verifyRustBindings") {
        val kotlinDir = file("generated/kotlin")
        val libraries =
            listOf("arm64-v8a", "x86_64").map { file("generated/jniLibs/$it/libmobile_ffi.so") } +
                file("generated/assets/licenses/rust.json")
        doLast {
            val missing =
                libraries.filterNot { it.isFile } +
                    listOfNotNull(kotlinDir.takeUnless { dir -> dir.walk().any { it.extension == "kt" } })
            if (missing.isNotEmpty()) {
                throw GradleException(
                    "Rust bindings missing (${missing.joinToString()}); run `cargo xtask android-build` at the repository root",
                )
            }
        }
    }

tasks.named("preBuild") { dependsOn(verifyRustBindings) }
