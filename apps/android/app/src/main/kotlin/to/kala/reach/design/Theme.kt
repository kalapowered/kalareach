// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Material 3 dressed in the design.

package to.kala.reach.design

import android.provider.Settings
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp

val kala: Palette
    @Composable @ReadOnlyComposable get() = LocalPalette.current

/** The person turned animations off, so things change place without moving. */
val LocalReducedMotion = staticCompositionLocalOf { false }

@Composable
fun KalaTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val p = if (dark) Dark else Light
    val base = if (dark) darkColorScheme() else lightColorScheme()
    val scheme = base.copy(
        primary = p.sage, onPrimary = p.onSage,
        primaryContainer = p.sageTint, onPrimaryContainer = p.sageText,
        secondary = p.sageText, onSecondary = p.onSage,
        secondaryContainer = p.sageTint, onSecondaryContainer = p.sageText,
        tertiary = p.amberText, onTertiary = p.ground,
        background = p.ground, onBackground = p.ink,
        surface = p.ground, onSurface = p.ink,
        surfaceVariant = p.fill, onSurfaceVariant = p.inkSecond,
        surfaceContainerLowest = p.ground, surfaceContainerLow = p.sheet,
        // Menus. In the dark no shadow parts them from what is below, so they are lighter than a card.
        surfaceContainer = if (dark) p.fillStrong else p.fill, surfaceContainerHigh = p.sheet, surfaceContainerHighest = p.fillStrong,
        surfaceTint = Color.Transparent,
        outline = p.line, outlineVariant = p.lineSoft,
        error = p.danger, onError = p.ground,
        scrim = p.scrim,
    )
    val context = LocalContext.current
    val reduced = remember {
        Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f
    }
    CompositionLocalProvider(LocalPalette provides p, LocalReducedMotion provides reduced) {
        MaterialTheme(
            colorScheme = scheme,
            typography = Typography(
                headlineLarge = Type.pageTitle,
                headlineMedium = Type.sheetTitle,
                titleLarge = Type.title,
                titleMedium = Type.bodyStrong,
                bodyLarge = Type.body,
                bodyMedium = Type.secondary,
                bodySmall = Type.footnote,
                labelLarge = Type.secondaryStrong,
                labelMedium = Type.footnoteStrong,
                labelSmall = Type.caption,
            ),
            shapes = Shapes(
                extraSmall = RoundedCornerShape(8.dp),
                small = RoundedCornerShape(Radius.small),
                medium = RoundedCornerShape(Radius.card),
                large = RoundedCornerShape(Radius.block),
                extraLarge = RoundedCornerShape(Radius.sheet),
            ),
            content = { AsTyped(content) },
        )
    }
}
