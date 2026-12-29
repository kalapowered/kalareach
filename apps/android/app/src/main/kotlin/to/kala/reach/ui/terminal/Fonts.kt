// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.terminal

import android.content.Context
import android.graphics.Typeface
import android.graphics.fonts.Font
import android.graphics.fonts.FontFamily
import to.kala.reach.R

// The mono font lacks many signs that terminal programs draw, and so do some phones. These four
// files hold them, cut from free fonts and no wider than a cell.
private val SIGNS = intArrayOf(R.font.signs_mono, R.font.signs_symbols, R.font.signs_more, R.font.signs_math)

fun terminalTypeface(context: Context): Typeface {
    fun family(id: Int) = FontFamily.Builder(Font.Builder(context.resources, id).build()).build()
    val builder = Typeface.CustomFallbackBuilder(family(R.font.mono_regular))
    for (id in SIGNS) builder.addCustomFallback(family(id))
    return builder.setSystemFallback("monospace").build()
}
