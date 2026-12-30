// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What goes on past its end fades out there, instead of being cut.

package to.kala.reach.design

import androidx.compose.foundation.gestures.ScrollableState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.changedToDown
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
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

/** The first 24 dp at the top fade in, while [on]: something stands above. */
fun Modifier.fadeTop(on: Boolean): Modifier = if (!on) this else this
    .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    .drawWithContent {
        drawContent()
        drawRect(
            Brush.verticalGradient(listOf(Color.Transparent, Color.Black), startY = 0f, endY = 24.dp.toPx()),
            blendMode = BlendMode.DstIn,
        )
    }

/** The tallest layer, in pixels, that every phone can draw apart. A taller one comes out black. */
private const val LAYER = 4096

/**
 * Put it before the scrolling itself, so that it stays at the end that is seen. What is taller than
 * a layer can be, such as a table of hundreds of rows, just ends there.
 */
fun Modifier.fadeEnd(state: ScrollableState): Modifier = this
    .graphicsLayer {
        compositingStrategy = if (size.height > LAYER) CompositingStrategy.Auto else CompositingStrategy.Offscreen
    }
    .drawWithContent {
        drawContent()
        if (!state.canScrollForward || size.height > LAYER) return@drawWithContent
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

/**
 * For an item of a row that scrolls sideways: cut by more than a sliver, it is not drawn and takes
 * no tap, because half a button says nothing. [row] is where the row's window is.
 */
@Composable
fun Modifier.wholeIn(row: () -> LayoutCoordinates?): Modifier {
    var whole by remember { mutableStateOf(true) }
    val sliver = with(LocalDensity.current) { 10.dp.toPx() }
    return onGloballyPositioned { item ->
        val window = row()?.takeIf { it.isAttached } ?: return@onGloballyPositioned
        val left = window.localPositionOf(item, Offset.Zero).x
        whole = maxOf(-left, left + item.size.width - window.size.width) <= sliver
    }
        .graphicsLayer { alpha = if (whole) 1f else 0f }
        .pointerInput(whole) {
            if (whole) return@pointerInput
            // Before the button sees it, so that a swipe still scrolls and a tap does nothing.
            awaitPointerEventScope {
                while (true) {
                    awaitPointerEvent(PointerEventPass.Initial).changes.forEach { if (it.changedToDown()) it.consume() }
                }
            }
        }
}
