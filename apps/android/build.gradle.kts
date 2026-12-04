// Module graph (design §P2): ffi -> core -> feature-* -> app; :ui, the
// design system, depends on nothing and serves features and the app.
// Moonlight stays behind :moonlight-bridge, which only :feature-screen may
// use. Any other project dependency fails configuration.
val features = listOf("inbox", "session", "terminal", "screen", "hosts").map { ":feature-$it" }

val allowedProjectDependencies: Map<String, Set<String>> =
    mapOf(
        ":ffi" to emptySet(),
        ":core" to setOf(":ffi"),
        ":ui" to emptySet(),
        ":moonlight-bridge" to emptySet(),
        ":app" to setOf(":core", ":ui") + features,
        ":architecture-tests" to emptySet(),
    ) + features.associateWith { if (it == ":feature-screen") setOf(":core", ":ui", ":moonlight-bridge") else setOf(":core", ":ui") }

subprojects {
    val allowed =
        allowedProjectDependencies[path]
            ?: throw GradleException("$path is not part of the module graph declared in the root build.gradle.kts")
    afterEvaluate {
        configurations.forEach { configuration ->
            configuration.dependencies.withType<ProjectDependency>().forEach { dependency ->
                if (dependency.path !in allowed) {
                    throw GradleException(
                        "$path must not depend on ${dependency.path} (configuration ${configuration.name}); " +
                            "allowed: ${allowed.sorted()}",
                    )
                }
            }
        }
    }
}
