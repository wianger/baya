package dev.wianger.cockpit.architecture

import com.lemonappdev.konsist.api.Konsist
import com.lemonappdev.konsist.api.container.KoScope
import com.lemonappdev.konsist.api.declaration.KoFileDeclaration
import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * Feature modules see the world only through `:core`: no storage, sockets,
 * HTTP clients or Moonlight internals.
 */
class ArchitectureTest {
    @Test
    fun featureModulesStayOffPlatformIo() {
        assertEquals(
            emptyList<String>(),
            violations(Konsist.scopeFromProject()) { it.moduleName.startsWith("feature-") },
        )
    }

    @Test
    fun ruleCatchesAViolatingFile() {
        assertEquals(
            listOf(
                "Violation.kt imports android.database.Cursor",
                "Violation.kt imports com.limelight.nvstream.NvConnection",
                "Violation.kt imports java.net.Socket",
                "Violation.kt imports okhttp3.OkHttpClient",
            ),
            violations(Konsist.scopeFromDirectory(FIXTURE)) { true },
        )
    }

    private fun violations(
        scope: KoScope,
        inScope: (KoFileDeclaration) -> Boolean,
    ): List<String> =
        scope.files
            .filter(inScope)
            .flatMap { file ->
                file.imports
                    .filter { import -> FORBIDDEN_PACKAGES.any { import.name.startsWith(it) } }
                    .map { "${file.nameWithExtension} imports ${it.name}" }
            }.sorted()

    private companion object {
        const val FIXTURE = "architecture-tests/src/test/resources/violation"
        val FORBIDDEN_PACKAGES = listOf("android.database.", "java.net.", "okhttp3.", "com.limelight.")
    }
}
