// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.session

import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.layout.layout

/** How high a text is, and at what width and size of letters. */
private data class Shape(val height: Int, val width: Int, val letters: Float)

/**
 * For a row of the conversation to call before it opens or closes by a tap, so that it stays under the finger.
 * With true, what is open goes on at its end, and nothing above that moves.
 */
val LocalUnfolds = staticCompositionLocalOf<(Boolean) -> Unit> { {} }

/**
 * For a row that grows, the item [id] in a [list] that is laid out from its end, where each new line
 * would push up what somebody reads further up. The list hears of a new height only together with
 * going that much further from its end, so that what they read stays where it is, also under a finger
 * that scrolls. This is so for a text that is being [written], and once a row was [tapped], for that
 * row and all below it. What the tapped row opens is brought into view, until the row stands at the
 * top: so it goes up as far as that needs. The [newest] row keeps the end in view with it. One that
 * only [goesOn] stays where it is.
 * [following]: the end is in view and is to stay so.
 */
@Composable
fun Modifier.steady(
    list: LazyListState, id: String, following: Boolean, written: Boolean, newest: Boolean = false,
    goesOn: () -> Boolean = { false }, tapped: () -> String? = { null },
): Modifier {
    // As it is, and as the list has it.
    var shape by remember { mutableStateOf<Shape?>(null) }
    var known by remember { mutableStateOf<Shape?>(null) }
    val follows by rememberUpdatedState(following)
    val last by rememberUpdatedState(newest)
    LaunchedEffect(list) {
        snapshotFlow { shape }.collect { now ->
            val was = known
            known = now
            if (follows || now == null || was == null || was.height == 0 || now.height == was.height) return@collect
            val rows = list.layoutInfo.visibleItemsInfo
            val at = rows.find { it.key == id }
            // The list keeps its first row in place itself. One below that is only measured ahead.
            if (at == null || at.index < list.firstVisibleItemIndex) return@collect
            // What grows above a row that was tapped grows upwards, away from it.
            val open = tapped()?.let { key -> rows.find { it.key == key } }
            if (if (open == null) !written else at.index > open.index) return@collect
            // A turned phone or larger letters make all of it longer or shorter, not only its end.
            val atItsEnd = now.width == was.width && now.letters == was.letters
            val below = (-at.offset).coerceAtLeast(0).toFloat()
            var grown = (now.height - was.height) * if (atItsEnd) 1f else below / was.height
            if (open == at && atItsEnd && grown > 0 && !goesOn()) {
                val top = list.layoutInfo.viewportEndOffset - list.layoutInfo.afterContentPadding
                // Its lower end comes to the end of the view, unless its first line would leave the view for it.
                val needs = maxOf(if (last) 0 else at.offset, at.offset + now.height - top).toFloat()
                grown = needs.coerceIn(-grown, grown)
            }
            if (grown > 0 && !list.canScrollForward) {
                // The first row is in view, so there is no way on yet until the new height is known.
                list.requestScrollToItem(list.firstVisibleItemIndex, list.firstVisibleItemScrollOffset + grown.toInt())
            } else {
                // Before it scrolls, or what grew while it was out of view would lead past the text.
                Snapshot.sendApplyNotifications()
                list.dispatchRawDelta(grown)
            }
        }
    }
    // What the list hasn't heard of yet doesn't lie over the next row.
    return drawWithContent {
        clipRect(-size.width, 0f, 2 * size.width, size.height) { this@drawWithContent.drawContent() }
    }.layout { measurable, constraints ->
        val placeable = measurable.measure(constraints)
        shape = Shape(placeable.height, constraints.maxWidth, density * fontScale)
        val height = known?.height.takeUnless { follows } ?: placeable.height
        layout(placeable.width, height) { placeable.place(0, 0) }
    }
}
