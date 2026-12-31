// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The way back to the newest message after reading further up, and from there to where the person
// stopped reading.

package to.kala.reach.ui.session

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.Icon
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import to.kala.reach.R
import to.kala.reach.design.Motion
import to.kala.reach.design.Space
import to.kala.reach.design.kala

/** Where the round button leads. */
enum class Way(val icon: ImageVector, val words: Int, val filled: Boolean) {
    End(Icons.Rounded.ArrowDownward, R.string.go_to_end, false),
    New(Icons.Rounded.ArrowDownward, R.string.go_to_new, true),
    Stopped(Icons.Rounded.ArrowUpward, R.string.go_to_stopped, true),
}

/** A small round button, or none for no [way]. Filled when something waits there that wasn't read. */
@Composable
fun ToEnd(way: Way?, modifier: Modifier = Modifier, go: () -> Unit) {
    val p = kala
    // It goes as it was, and doesn't turn into another one on the way.
    val last = remember { arrayOf(Way.End) }
    val face = way ?: last[0]
    last[0] = face
    AnimatedVisibility(
        way != null, modifier,
        enter = fadeIn(tween(Motion.REDUCED_MS)) + scaleIn(tween(Motion.REDUCED_MS, easing = Motion.out), 0.9f),
        exit = fadeOut(tween(Motion.PRESS_MS)) + scaleOut(tween(Motion.PRESS_MS), 0.9f),
    ) {
        SmallFloatingActionButton(
            go, Modifier.padding(Space.xs).testTag("to-end"), shape = CircleShape,
            containerColor = if (face.filled) p.sage else p.surface,
            contentColor = if (face.filled) p.onSage else p.inkSecond,
        ) {
            Icon(face.icon, stringResource(face.words))
        }
    }
}
