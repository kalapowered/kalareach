// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What goes on past its end fades out there, instead of being cut.

package to.kala.reach.design

import androidx.compose.foundation.gestures.ScrollableState
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp

/** The last 24 dp at the bottom fade out, while [on]. */
fun Modifier.fadeBottom(on: Boolean): Modifier = if (!on) this else this
    .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    .drawWithContent {
        drawContent()
        drawRect(
            Brush.verticalGradient(listOf(Color.Black, Color.Transparent), startY = size.height - 24.dp.toPx(), endY = size.height),
            blendMode = BlendMode.DstIn,
        )
    }

/** Put it before the scrolling itself, so that it stays at the end that is seen. */
fun Modifier.fadeEnd(state: ScrollableState): Modifier = this
    .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    .drawWithContent {
        drawContent()
        if (!state.canScrollForward) return@drawWithContent
        val width = 24.dp.toPx()
        val right = layoutDirection == LayoutDirection.Ltr
        drawRect(
            Brush.horizontalGradient(
                listOf(Color.Black, Color.Transparent),
                startX = if (right) size.width - width else width,
                endX = if (right) size.width else 0f,
            ),
            blendMode = BlendMode.DstIn,
        )
    }
