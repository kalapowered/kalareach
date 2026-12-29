// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The colours, type, spacing and motion of the design, in one place.

package to.kala.reach.design

import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import to.kala.reach.R

@Immutable
data class Palette(
    val dark: Boolean,
    val ground: Color,
    val fill: Color,
    val fillStrong: Color,
    val sheet: Color,
    val surface: Color,
    val line: Color,
    val lineSoft: Color,
    val ink: Color,
    val inkSecond: Color,
    val inkThird: Color,
    /** Sage for words. */
    val sageText: Color,
    /** Sage for buttons. */
    val sage: Color,
    val onSage: Color,
    val sageTint: Color,
    val segmentOn: Color,
    val amber: Color,
    val amberText: Color,
    val amberLeaf: Color,
    /** The light on the floor under a leaf, and the wash behind a row that needs you. */
    val beamAlpha: Float,
    val washAlpha: Float,
    val ok: Color,
    val danger: Color,
    /** A block of code: dark in both themes. */
    val block: Color,
    val blockText: Color,
    val blockDim: Color,
    val tty: Color,
    val ttyText: Color,
    val scrim: Color,
)

val Light = Palette(
    dark = false,
    ground = Color(0xFFFAFAF8), fill = Color(0xFFF0EFEB), fillStrong = Color(0xFFE6E4DF),
    sheet = Color(0xFFFAFAF8), surface = Color(0xFFFFFFFF), line = Color(0xFFD8D5CF), lineSoft = Color(0xFFE4E2DC),
    ink = Color(0xFF071217), inkSecond = Color(0xFF48515C), inkThird = Color(0xFF626874),
    sageText = Color(0xFF3B6656), sage = Color(0xFF44705F), onSage = Color(0xFFFFFFFF), sageTint = Color(0xFFE3EDE8),
    segmentOn = Color(0xFFFFFFFF),
    amber = Color(0xFFFDB333), amberText = Color(0xFF875300), amberLeaf = Color(0xFFFDB333),
    beamAlpha = 0.52f, washAlpha = 0.15f,
    ok = Color(0xFF2C6E4F), danger = Color(0xFFB03A2E),
    block = Color(0xFF0E1B22), blockText = Color(0xFFF2F1EE), blockDim = Color(0xFFA3B3B8),
    tty = Color(0xFFFDFDFC), ttyText = Color(0xFF0E1B22),
    scrim = Color(0x57071217),
)

val Dark = Palette(
    dark = true,
    ground = Color(0xFF09141A), fill = Color(0xFF132229), fillStrong = Color(0xFF1C2E37),
    sheet = Color(0xFF101E25), surface = Color(0xFF14242C), line = Color(0xFF2A3D46), lineSoft = Color(0xFF1C2C34),
    ink = Color(0xFFF2F1EE), inkSecond = Color(0xFFB4BEC1), inkThird = Color(0xFF8F9CA1),
    sageText = Color(0xFF9DC4B7), sage = Color(0xFF8FB4A8), onSage = Color(0xFF071217), sageTint = Color(0xFF17302C),
    segmentOn = Color(0xFF2C424C),
    amber = Color(0xFFFDB333), amberText = Color(0xFFFDC056), amberLeaf = Color(0xFFFFC152),
    beamAlpha = 0.30f, washAlpha = 0.06f,
    ok = Color(0xFF80CBA4), danger = Color(0xFFF59186),
    block = Color(0xFF040B0E), blockText = Color(0xFFEDEFEC), blockDim = Color(0xFF8FA2A8),
    tty = Color(0xFF050D11), ttyText = Color(0xFFE6EAE7),
    scrim = Color(0x9E000406),
)

val LocalPalette = staticCompositionLocalOf { Light }

object Space {
    val xxs = 4.dp
    val xs = 8.dp
    val s = 12.dp
    val m = 16.dp
    val page = 20.dp
    val l = 24.dp
    val xl = 32.dp
    /** Where the words of a row start; its signal is centred at 28. */
    val rowText = 48.dp
}

object Radius {
    val sheet = 28.dp
    val block = 18.dp
    val card = 16.dp
    val small = 10.dp
}

/** Nothing a finger touches is smaller. */
val TouchTarget = 48.dp

object Motion {
    val push = CubicBezierEasing(0.32f, 0.72f, 0f, 1f)
    val out = CubicBezierEasing(0.23f, 1f, 0.32f, 1f)
    const val PUSH_MS = 440
    const val PRESS_MS = 140
    const val SWAP_MS = 140
    const val REDUCED_MS = 200
    const val UNDER = 0.28f
}

val Mono = FontFamily(
    Font(R.font.mono_regular, FontWeight.Normal),
    Font(R.font.mono_medium, FontWeight.Medium),
    Font(R.font.mono_medium, FontWeight.SemiBold),
    Font(R.font.mono_bold, FontWeight.Bold),
)

/** The wordmark only. */
val KalaFont = FontFamily(Font(R.font.kala))

object Type {
    val pageTitle = TextStyle(fontSize = 34.sp, lineHeight = 40.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.01).em)
    val sheetTitle = TextStyle(fontSize = 26.sp, lineHeight = 32.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.01).em)
    val title = TextStyle(fontSize = 22.sp, lineHeight = 28.sp, fontWeight = FontWeight.Bold)
    val body = TextStyle(fontSize = 17.sp, lineHeight = 24.sp)
    val bodyStrong = TextStyle(fontSize = 17.sp, lineHeight = 22.sp, fontWeight = FontWeight.SemiBold)
    val secondary = TextStyle(fontSize = 15.sp, lineHeight = 20.sp)
    val secondaryStrong = TextStyle(fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold)
    val footnote = TextStyle(fontSize = 13.sp, lineHeight = 18.sp)
    val footnoteStrong = TextStyle(fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.SemiBold)
    val caption = TextStyle(fontSize = 12.sp, lineHeight = 16.sp)
    val mono = TextStyle(fontFamily = Mono, fontSize = 14.sp, lineHeight = 20.sp)
    val monoSmall = TextStyle(fontFamily = Mono, fontSize = 12.5.sp, lineHeight = 18.sp)
}
