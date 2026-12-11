package dev.wianger.collie.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.sp

private fun variable(
    resource: Int,
    weight: FontWeight,
) = Font(resource, weight, variationSettings = FontVariation.Settings(FontVariation.weight(weight.weight)))

private val weights = listOf(FontWeight.Normal, FontWeight.Medium, FontWeight.SemiBold, FontWeight.Bold)

/** Inter, for everything but code. */
val Inter = FontFamily(weights.map { variable(R.font.inter, it) })

/** JetBrains Mono, for code, paths, commands and terminals. */
val JetBrainsMono = FontFamily(weights.map { variable(R.font.jetbrains_mono, it) })

/** Colors Material has no slot for. */
@Immutable
data class CollieColors(
    val live: Color,
    val idle: Color,
    val dead: Color,
    val warning: Color,
    val added: Color,
    val removed: Color,
    val codeBackground: Color,
    /** What floats above the page, like the composer's dock. */
    val raised: Color,
    /** A well set into something raised, like a command in the dock. */
    val inset: Color,
    /** Highlighted code. */
    val code: CodeColors,
)

// Collie's palette comes from its mark: charcoal ink on warm cream, and in
// the dark the same two the other way round. One accent, an amber from
// herdr's orange, for what waits on the user; everything else is ink.

private val LightCollie =
    CollieColors(
        live = Color(0xFF2E7D4F),
        idle = Color(0xFF7A766C),
        dead = Color(0xFFB3261E),
        warning = Color(0xFF9A5812),
        added = Color(0xFF2E6B3F),
        removed = Color(0xFFA33A2E),
        codeBackground = Color(0xFFEFEBE3),
        raised = Color(0xFFFFFFFF),
        inset = Color(0xFFEFEBE3),
        code = LightCode,
    )

private val DarkCollie =
    CollieColors(
        live = Color(0xFF8FCB9F),
        idle = Color(0xFF9C978C),
        dead = Color(0xFFF2B8B5),
        warning = Color(0xFFF0B067),
        added = Color(0xFF8FCB9F),
        removed = Color(0xFFF0A196),
        codeBackground = Color(0xFF1F2125),
        raised = Color(0xFF212327),
        inset = Color(0xFF141517),
        code = DarkCode,
    )

private val Light: ColorScheme =
    lightColorScheme(
        primary = Color(0xFF303438),
        onPrimary = Color(0xFFF4F1E9),
        primaryContainer = Color(0xFFE4DFD3),
        onPrimaryContainer = Color(0xFF1F2124),
        inversePrimary = Color(0xFFF4F1E9),
        secondary = Color(0xFF5D5F63),
        onSecondary = Color(0xFFF8F6F0),
        secondaryContainer = Color(0xFFE8E4DA),
        onSecondaryContainer = Color(0xFF2A2C30),
        tertiary = Color(0xFF9A5812),
        onTertiary = Color(0xFFFFFFFF),
        tertiaryContainer = Color(0xFFF6DFC4),
        onTertiaryContainer = Color(0xFF3B2100),
        background = Color(0xFFF8F6F0),
        onBackground = Color(0xFF1F2124),
        surface = Color(0xFFF8F6F0),
        onSurface = Color(0xFF1F2124),
        surfaceVariant = Color(0xFFE8E4DA),
        onSurfaceVariant = Color(0xFF4A4C50),
        surfaceTint = Color(0xFF303438),
        inverseSurface = Color(0xFF303438),
        inverseOnSurface = Color(0xFFF4F1E9),
        error = Color(0xFFB3261E),
        onError = Color(0xFFFFFFFF),
        errorContainer = Color(0xFFF9DEDC),
        onErrorContainer = Color(0xFF410E0B),
        outline = Color(0xFF8A867C),
        outlineVariant = Color(0xFFD7D2C6),
        scrim = Color(0xFF000000),
        surfaceBright = Color(0xFFFFFDF8),
        surfaceDim = Color(0xFFE2DDD2),
        surfaceContainerLowest = Color(0xFFFFFFFF),
        surfaceContainerLow = Color(0xFFF3F0E8),
        surfaceContainer = Color(0xFFEEEAE1),
        surfaceContainerHigh = Color(0xFFE8E4DA),
        surfaceContainerHighest = Color(0xFFE2DDD2),
    )

private val Dark: ColorScheme =
    darkColorScheme(
        primary = Color(0xFFF4F1E9),
        onPrimary = Color(0xFF303438),
        primaryContainer = Color(0xFF3B3F44),
        onPrimaryContainer = Color(0xFFF4F1E9),
        inversePrimary = Color(0xFF303438),
        secondary = Color(0xFFC9C5BB),
        onSecondary = Color(0xFF2A2C30),
        secondaryContainer = Color(0xFF34373B),
        onSecondaryContainer = Color(0xFFE6E2D8),
        tertiary = Color(0xFFF0B067),
        onTertiary = Color(0xFF3B2100),
        tertiaryContainer = Color(0xFF5A3A10),
        onTertiaryContainer = Color(0xFFFFDDB5),
        background = Color(0xFF17191C),
        onBackground = Color(0xFFECE8DF),
        surface = Color(0xFF17191C),
        onSurface = Color(0xFFECE8DF),
        surfaceVariant = Color(0xFF2B2E32),
        onSurfaceVariant = Color(0xFFBDB8AD),
        surfaceTint = Color(0xFFF4F1E9),
        inverseSurface = Color(0xFFECE8DF),
        inverseOnSurface = Color(0xFF303438),
        error = Color(0xFFF2B8B5),
        onError = Color(0xFF601410),
        errorContainer = Color(0xFF8C1D18),
        onErrorContainer = Color(0xFFF9DEDC),
        outline = Color(0xFF8D8A82),
        outlineVariant = Color(0xFF3F4247),
        scrim = Color(0xFF000000),
        surfaceBright = Color(0xFF3A3D41),
        surfaceDim = Color(0xFF17191C),
        surfaceContainerLowest = Color(0xFF111315),
        surfaceContainerLow = Color(0xFF1C1E22),
        surfaceContainer = Color(0xFF212327),
        surfaceContainerHigh = Color(0xFF2B2E32),
        surfaceContainerHighest = Color(0xFF36393D),
    )

/** Inter throughout, titles a step bolder; built once. */
private val CollieTypography: Typography =
    Typography().let { base ->
        fun TextStyle.inter() = copy(fontFamily = Inter)
        Typography(
            displayLarge = base.displayLarge.inter(),
            displayMedium = base.displayMedium.inter(),
            displaySmall = base.displaySmall.inter(),
            headlineLarge = base.headlineLarge.inter(),
            headlineMedium = base.headlineMedium.inter(),
            headlineSmall = base.headlineSmall.inter(),
            titleLarge = base.titleLarge.inter().copy(fontWeight = FontWeight.SemiBold),
            titleMedium = base.titleMedium.inter().copy(fontWeight = FontWeight.SemiBold),
            titleSmall = base.titleSmall.inter().copy(fontWeight = FontWeight.Medium),
            bodyLarge = base.bodyLarge.inter(),
            bodyMedium = base.bodyMedium.inter(),
            bodySmall = base.bodySmall.inter(),
            labelLarge = base.labelLarge.inter(),
            labelMedium = base.labelMedium.inter(),
            labelSmall = base.labelSmall.inter(),
        )
    }

/** Monospaced text for code and terminals. */
val CodeStyle = TextStyle(fontFamily = JetBrainsMono, fontSize = 13.sp, lineHeight = 18.sp)

/**
 * The keyboard for paths, commands and addresses: ASCII, so a CJK
 * keyboard opens in its Latin layout, with no autocorrect or capitals.
 */
val CodeKeyboard =
    KeyboardOptions(
        capitalization = KeyboardCapitalization.None,
        autoCorrectEnabled = false,
        keyboardType = KeyboardType.Ascii,
    )

private val LocalCollieColors = staticCompositionLocalOf { LightCollie }

/** Collie's own colors, beside [MaterialTheme.colorScheme]. */
object Collie {
    val colors: CollieColors
        @Composable get() = LocalCollieColors.current
}

@Composable
fun CollieTheme(
    dark: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    CompositionLocalProvider(
        LocalCollieColors provides if (dark) DarkCollie else LightCollie,
        LocalReducedMotion provides observeReducedMotion(),
    ) {
        MaterialTheme(
            colorScheme = if (dark) Dark else Light,
            typography = CollieTypography,
            content = content,
        )
    }
}
