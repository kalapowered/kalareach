// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// For a button that sends what was typed.

package to.kala.reach.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalView

/**
 * Runs what is given to it behind the letters that the keyboard has handed over already. They wait in
 * line for the main thread, and on a busy phone a touch overtakes them there: Send tapped right after
 * the last letter would go without it.
 */
@Composable
fun rememberAfterTyping(): (() -> Unit) -> Unit {
    val view = LocalView.current
    return remember(view) { { send -> view.post(send) } }
}
