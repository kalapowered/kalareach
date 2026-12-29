// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The name of what a program wants to do ("Run a command") read as its wish, not as an order.

package to.kala.reach.ui.asks

import androidx.annotation.StringRes
import androidx.compose.runtime.Composable
import androidx.compose.ui.res.stringResource

/** [title] put into [words] ("Wants to %1$s"). A question, or nothing, stays as it is. */
@Composable
fun wanted(title: String, @StringRes words: Int): String =
    if (title.isBlank() || title.endsWith('?')) title
    else stringResource(words, title.replaceFirstChar { it.lowercase() })
