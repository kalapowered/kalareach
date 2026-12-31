// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What goes on past its end fades out there, instead of being cut.

package to.kala.reach.design

import androidx.compose.foundation.gestures.ScrollableState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.changedToDown
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.Dp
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
 * For a row of buttons, before the scrolling itself: both ends fade out where the row goes on, over so
 * much of it that a button which is cut there dissolves and says that more follows. Where it can
 * hardly be seen, it takes no tap: a finger that misses what stands beside the row would press it.
 */
@Composable
fun Modifier.fadeSides(state: ScrollableState, over: Dp = 44.dp): Modifier {
    val ltr = LocalLayoutDirection.current == LayoutDirection.Ltr
    return this
        .graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
        .drawWithContent {
            drawContent()
            val width = over.toPx()
            val left = if (ltr) state.canScrollBackward else state.canScrollForward
            val right = if (ltr) state.canScrollForward else state.canScrollBackward
            val clear = listOf(Color.Transparent, Color.Black)
            if (left) drawRect(Brush.horizontalGradient(clear, 0f, width), blendMode = BlendMode.DstIn)
            if (right) drawRect(Brush.horizontalGradient(clear.reversed(), size.width - width, size.width), blendMode = BlendMode.DstIn)
        }
        .pointerInput(state, over, ltr) {
            val hidden = over.toPx() / 2
            awaitPointerEventScope {
                while (true) {
                    // Before the button sees it, so that a swipe still scrolls.
                    for (touch in awaitPointerEvent(PointerEventPass.Initial).changes) {
                        if (!touch.changedToDown()) continue
                        val x = touch.position.x
                        val left = x < hidden && if (ltr) state.canScrollBackward else state.canScrollForward
                        val right = x > size.width - hidden && if (ltr) state.canScrollForward else state.canScrollBackward
                        if (left || right) touch.consume()
                    }
                }
            }
        }
}
