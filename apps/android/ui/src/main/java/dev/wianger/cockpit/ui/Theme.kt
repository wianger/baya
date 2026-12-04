package dev.wianger.cockpit.ui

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
data class CockpitColors(
    val live: Color,
    val idle: Color,
    val dead: Color,
    val warning: Color,
    val added: Color,
    val removed: Color,
    val codeBackground: Color,
)

private val LightCockpit =
    CockpitColors(
        live = Color(0xFF1E8E3E),
        idle = Color(0xFF5F6368),
        dead = Color(0xFFB3261E),
        warning = Color(0xFFB06000),
        added = Color(0xFF1E6B34),
        removed = Color(0xFFA0262A),
        codeBackground = Color(0xFFF1F3F4),
    )

private val DarkCockpit =
    CockpitColors(
        live = Color(0xFF81C995),
        idle = Color(0xFF9AA0A6),
        dead = Color(0xFFF2B8B5),
        warning = Color(0xFFFDD663),
        added = Color(0xFF81C995),
        removed = Color(0xFFF28B82),
        codeBackground = Color(0xFF1E2124),
    )

private val Light: ColorScheme =
    lightColorScheme(
        primary = Color(0xFF2B5BB5),
        onPrimary = Color.White,
        primaryContainer = Color(0xFFD9E2FF),
        onPrimaryContainer = Color(0xFF001A43),
        secondary = Color(0xFF575E71),
        secondaryContainer = Color(0xFFDBE2F9),
        onSecondaryContainer = Color(0xFF141B2C),
        tertiary = Color(0xFF715573),
        tertiaryContainer = Color(0xFFFBD7FC),
        background = Color(0xFFFAF9FD),
        surface = Color(0xFFFAF9FD),
        surfaceContainerLowest = Color.White,
        surfaceContainerLow = Color(0xFFF4F3F8),
        surfaceContainer = Color(0xFFEEEDF2),
        surfaceContainerHigh = Color(0xFFE8E7EC),
        surfaceContainerHighest = Color(0xFFE3E2E6),
        error = Color(0xFFB3261E),
    )

private val Dark: ColorScheme =
    darkColorScheme(
        primary = Color(0xFFB0C6FF),
        onPrimary = Color(0xFF002D6D),
        primaryContainer = Color(0xFF0F4399),
        onPrimaryContainer = Color(0xFFD9E2FF),
        secondary = Color(0xFFBFC6DC),
        secondaryContainer = Color(0xFF3F4759),
        onSecondaryContainer = Color(0xFFDBE2F9),
        tertiary = Color(0xFFDEBCDF),
        tertiaryContainer = Color(0xFF583E5B),
        background = Color(0xFF121316),
        surface = Color(0xFF121316),
        surfaceContainerLowest = Color(0xFF0D0E11),
        surfaceContainerLow = Color(0xFF1A1B1F),
        surfaceContainer = Color(0xFF1E1F23),
        surfaceContainerHigh = Color(0xFF292A2D),
        surfaceContainerHighest = Color(0xFF343538),
        error = Color(0xFFF2B8B5),
    )

private fun typography(): Typography {
    val base = Typography()

    fun TextStyle.inter() = copy(fontFamily = Inter)
    return Typography(
        displayLarge = base.displayLarge.inter(),
        displayMedium = base.displayMedium.inter(),
        displaySmall = base.displaySmall.inter(),
        headlineLarge = base.headlineLarge.inter(),
        headlineMedium = base.headlineMedium.inter(),
        headlineSmall = base.headlineSmall.inter(),
        titleLarge = base.titleLarge.inter().copy(fontWeight = FontWeight.SemiBold),
        titleMedium = base.titleMedium.inter().copy(fontWeight = FontWeight.SemiBold),
        titleSmall = base.titleSmall.inter(),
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

private val LocalCockpitColors = staticCompositionLocalOf { LightCockpit }

/** Cockpit's own colors, beside [MaterialTheme.colorScheme]. */
object Cockpit {
    val colors: CockpitColors
        @Composable get() = LocalCockpitColors.current
}

@Composable
fun CockpitTheme(
    dark: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    CompositionLocalProvider(LocalCockpitColors provides if (dark) DarkCockpit else LightCockpit) {
        MaterialTheme(
            colorScheme = if (dark) Dark else Light,
            typography = typography(),
            content = content,
        )
    }
}
