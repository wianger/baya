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
    ":ui",
    ":feature-inbox",
    ":feature-session",
    ":feature-terminal",
    ":feature-screen",
    ":feature-hosts",
    ":moonlight-bridge",
    ":app",
    ":architecture-tests",
)
