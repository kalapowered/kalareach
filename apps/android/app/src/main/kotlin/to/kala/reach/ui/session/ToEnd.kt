// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The way back to the newest message after reading further up.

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
import androidx.compose.material3.Icon
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import to.kala.reach.R
import to.kala.reach.design.Motion
import to.kala.reach.design.Space
import to.kala.reach.design.kala

/** A small round button. Filled when something [unread] waits down there. */
@Composable
fun ToEnd(shown: Boolean, unread: Boolean, modifier: Modifier = Modifier, go: () -> Unit) {
    val p = kala
    AnimatedVisibility(
        shown, modifier,
        enter = fadeIn(tween(Motion.REDUCED_MS)) + scaleIn(tween(Motion.REDUCED_MS, easing = Motion.out), 0.9f),
        exit = fadeOut(tween(Motion.PRESS_MS)) + scaleOut(tween(Motion.PRESS_MS), 0.9f),
    ) {
        SmallFloatingActionButton(
            go, Modifier.padding(Space.xs).testTag("to-end"), shape = CircleShape,
            containerColor = if (unread) p.sage else p.surface, contentColor = if (unread) p.onSage else p.inkSecond,
        ) {
            Icon(Icons.Rounded.ArrowDownward, stringResource(if (unread) R.string.go_to_new else R.string.go_to_end))
        }
    }
}
