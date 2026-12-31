// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.session

import androidx.compose.animation.animateContentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier

/**
 * What a row that opens and closes tells the conversation, which is laid out from its end: without a
 * word it would open upwards, and what was tapped would be gone from under the finger.
 */
class Unfolding(
    /** Before the row changes. */
    val begins: () -> Unit,
    /** It has its new height. */
    val ended: () -> Unit,
)

val LocalUnfolding = staticCompositionLocalOf { Unfolding({}, {}) }

/** For the row that opens and closes: it takes its new height in a movement. */
@Composable
fun Modifier.unfolds(): Modifier {
    val unfolding = LocalUnfolding.current
    return animateContentSize { _, _ -> unfolding.ended() }
}
