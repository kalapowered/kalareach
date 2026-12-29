// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// All of a change that waits to be allowed, over the whole screen.

package to.kala.reach.ui.asks

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import to.kala.reach.R
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.ui.session.DiffView

@Composable
fun FullChange(file: String, diff: String, seen: () -> Unit, close: () -> Unit) {
    val reached by rememberUpdatedState(seen)
    Dialog(close, DialogProperties(usePlatformDefaultWidth = false)) {
        val down = rememberScrollState()
        LaunchedEffect(down) {
            snapshotFlow { down.maxValue != Int.MAX_VALUE && down.value >= down.maxValue }.collect { if (it) reached() }
        }
        Column(Modifier.fillMaxSize().background(kala.ground).padding(Space.page)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(file, Modifier.weight(1f), style = Type.mono, maxLines = 3, overflow = TextOverflow.Ellipsis)
                TextAction(stringResource(R.string.close), close)
            }
            DiffView(diff, Modifier.fillMaxWidth().weight(1f).padding(top = Space.xs), down)
        }
    }
}
