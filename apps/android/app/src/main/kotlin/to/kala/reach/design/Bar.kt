// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The bar beside a failed command or a quotation.

package to.kala.reach.design

import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp

/**
 * A bar along the start edge, as tall as what it stands beside. It is drawn, not laid out: a row
 * that asks what it holds how tall that is ends the app when that is thousands of lines.
 */
fun Modifier.startBar(color: Color): Modifier = drawBehind {
    val width = 3.dp.toPx()
    val x = if (layoutDirection == LayoutDirection.Rtl) size.width - width else 0f
    drawRect(color, Offset(x, 0f), Size(width, size.height))
}
