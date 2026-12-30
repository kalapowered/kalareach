// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Two things on one line while both fit, which large text often doesn't let them.

package to.kala.reach.design

import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.constrainHeight
import androidx.compose.ui.unit.constrainWidth
import kotlin.math.max

/** How wide [text] is on one line, in pixels. */
@Composable
fun widthOf(text: String, style: TextStyle): Int =
    rememberTextMeasurer().measure(text, style, softWrap = false, maxLines = 1).size.width

/**
 * [first] and [second] on one line while [first] fits whole beside it. Where it doesn't, [second]
 * goes below and [first] has the whole width: a name is never cut to make room for what goes with it.
 *
 * With [atEnd] the second stands at the end of the line, else right after the first, with [between]
 * drawn there if there is one. [firstNeeds] is for a first that can't say how wide it would be.
 * A second that gives way, as a folder does, says in [secondNeeds] how much it needs at least, and
 * gets what the first leaves.
 */
@Composable
fun Beside(
    modifier: Modifier = Modifier,
    gap: Dp = Space.xs,
    atEnd: Boolean = true,
    firstNeeds: Int? = null,
    secondNeeds: Int? = null,
    between: (@Composable () -> Unit)? = null,
    first: @Composable () -> Unit,
    second: @Composable () -> Unit,
) {
    Layout(listOf(first, second, between ?: {}), modifier) { (firsts, seconds, betweens), constraints ->
        val loose = constraints.copy(minWidth = 0, minHeight = 0)
        val room = constraints.maxWidth
        val dot = betweens.firstOrNull()?.measure(loose)
        val space = dot?.width ?: gap.roundToPx()
        val wanted = firstNeeds ?: firsts.first().maxIntrinsicWidth(Constraints.Infinity)
        val together: Boolean
        val one: androidx.compose.ui.layout.Placeable
        val two: androidx.compose.ui.layout.Placeable
        if (secondNeeds == null) {
            two = seconds.first().measure(loose)
            together = wanted.toLong() + space + two.width <= room
            one = firsts.first().measure(if (together) loose.copy(maxWidth = room - space - two.width) else loose)
        } else {
            together = wanted.toLong() + space + secondNeeds <= room
            one = firsts.first().measure(loose)
            two = seconds.first().measure(if (together) loose.copy(maxWidth = max(room - space - one.width, 0)) else loose)
        }
        val height = if (together) max(one.height, two.height) else one.height + two.height
        val width = if (atEnd) room else if (together) one.width + space + two.width else max(one.width, two.width)
        layout(constraints.constrainWidth(width), constraints.constrainHeight(height)) {
            if (together) {
                one.placeRelative(0, (height - one.height) / 2)
                dot?.placeRelative(one.width, (height - dot.height) / 2)
                two.placeRelative(if (atEnd) room - two.width else one.width + space, (height - two.height) / 2)
            } else {
                one.placeRelative(0, 0)
                two.placeRelative(0, one.height)
            }
        }
    }
}
