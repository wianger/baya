pluginManagement {
    includeBuild("build-logic")
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "cockpit"

include(
    ":ffi",
    ":core",
    ":feature-inbox",
    ":feature-session",
    ":feature-terminal",
    ":feature-screen",
    ":feature-trust",
    ":moonlight-bridge",
    ":app",
    ":architecture-tests",
    // P0-only device probe that decides the AdminCert signature algorithm.
    ":keymint-probe",
)
