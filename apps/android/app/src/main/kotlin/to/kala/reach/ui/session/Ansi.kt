// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Command output keeps its colours. Styles (SGR) become spans; other escapes are dropped.

package to.kala.reach.ui.session

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration

internal val ANSI_DARK = listOf(
    0xFF8FA2A8, 0xFFF59186, 0xFF80CBA4, 0xFFE6C36A, 0xFF8AB4F8, 0xFFD7A6E8, 0xFF7FD0D6, 0xFFEDEFEC,
    0xFFA3B3B8, 0xFFFFB0A6, 0xFFA6E3C1, 0xFFF5D98B, 0xFFADC8FA, 0xFFE6C2F2, 0xFFA8E4E8, 0xFFFFFFFF,
).map { Color(it) }

internal val ANSI_LIGHT = listOf(
    0xFF071217, 0xFFB03A2E, 0xFF2C6E4F, 0xFF875300, 0xFF2457A6, 0xFF7B3F92, 0xFF1D6B73, 0xFF626874,
    0xFF48515C, 0xFFC4473A, 0xFF3A7F5E, 0xFF9A6200, 0xFF3A6BBA, 0xFF8E52A6, 0xFF2A7D86, 0xFF071217,
).map { Color(it) }

private data class Sgr(
    val fg: Color? = null,
    val bg: Color? = null,
    val bold: Boolean = false,
    val dim: Boolean = false,
    val italic: Boolean = false,
    val underline: Boolean = false,
    val inverse: Boolean = false,
)

fun ansi(text: String, dark: Boolean, ink: Color, ground: Color): AnnotatedString {
    val palette = if (dark) ANSI_DARK else ANSI_LIGHT
    val out = AnnotatedString.Builder()
    var style = Sgr()
    var i = 0
    var start = 0
    var spanStart = 0

    fun flush(end: Int) {
        if (end > start) out.append(text, start, end)
    }

    fun close() {
        val s = style
        if (s != Sgr() && out.length > spanStart) {
            var fg = s.fg ?: ink
            var bg = s.bg
            if (s.inverse) {
                val f = fg
                fg = bg ?: ground
                bg = f
            }
            if (s.dim) fg = fg.copy(alpha = 0.65f)
            out.addStyle(
                SpanStyle(
                    color = fg,
                    background = bg ?: Color.Unspecified,
                    fontWeight = if (s.bold) FontWeight.Bold else null,
                    fontStyle = if (s.italic) FontStyle.Italic else null,
                    textDecoration = if (s.underline) TextDecoration.Underline else null,
                ),
                spanStart, out.length,
            )
        }
        spanStart = out.length
    }

    while (i < text.length) {
        val c = text[i]
        if (c == '\u001b') {
            flush(i)
            var j = i + 1
            if (j < text.length && text[j] == '[') {
                j++
                val from = j
                while (j < text.length && text[j] !in '@'..'~') j++
                if (j < text.length && text[j] == 'm') {
                    close()
                    style = apply(style, text.substring(from, j), palette)
                }
                j++
            } else if (j < text.length && text[j] == ']') {
                // An operating system command ends with BEL or ESC \.
                while (j < text.length && text[j] != '\u0007' && !(text[j] == '\u001b' && text.getOrNull(j + 1) == '\\')) j++
                j += if (j < text.length && text[j] == '\u001b') 2 else 1
            } else {
                j++
            }
            i = minOf(j, text.length)
            start = i
            continue
        }
        if (c == '\r') {
            flush(i)
            start = i + 1
        }
        i++
    }
    flush(text.length)
    close()
    return out.toAnnotatedString()
}

private fun apply(now: Sgr, codes: String, palette: List<Color>): Sgr {
    var s = now
    val list = if (codes.isEmpty()) listOf(0) else codes.split(';', ':').map { it.toIntOrNull() ?: 0 }
    var i = 0
    fun extended(): Color? {
        return when (list.getOrNull(i + 1)) {
            5 -> list.getOrNull(i + 2)?.let { n -> i += 2; indexed(n, palette) }
            2 -> if (i + 4 < list.size) Color(list[i + 2], list[i + 3], list[i + 4]).also { i += 4 } else null
            else -> null
        }
    }
    while (i < list.size) {
        when (val n = list[i]) {
            0 -> s = Sgr()
            1 -> s = s.copy(bold = true)
            2 -> s = s.copy(dim = true)
            3 -> s = s.copy(italic = true)
            4 -> s = s.copy(underline = true)
            7 -> s = s.copy(inverse = true)
            22 -> s = s.copy(bold = false, dim = false)
            23 -> s = s.copy(italic = false)
            24 -> s = s.copy(underline = false)
            27 -> s = s.copy(inverse = false)
            in 30..37 -> s = s.copy(fg = palette[n - 30])
            38 -> s = s.copy(fg = extended())
            39 -> s = s.copy(fg = null)
            in 40..47 -> s = s.copy(bg = palette[n - 40])
            48 -> s = s.copy(bg = extended())
            49 -> s = s.copy(bg = null)
            in 90..97 -> s = s.copy(fg = palette[n - 90 + 8])
            in 100..107 -> s = s.copy(bg = palette[n - 100 + 8])
        }
        i++
    }
    return s
}

private fun indexed(n: Int, palette: List<Color>): Color = when {
    n < 16 -> palette[n.coerceAtLeast(0)]
    n < 232 -> {
        val c = n - 16
        fun level(v: Int) = if (v == 0) 0 else 55 + v * 40
        Color(level(c / 36), level(c / 6 % 6), level(c % 6))
    }
    else -> (8 + (n - 232).coerceAtMost(23) * 10).let { Color(it, it, it) }
}
