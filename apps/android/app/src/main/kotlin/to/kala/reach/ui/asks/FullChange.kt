// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// All of a change that waits to be allowed, over the whole screen.

package to.kala.reach.ui.asks

import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.unit.dp
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import to.kala.reach.R
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.ui.session.DiffView

@Composable
fun FullChange(file: String, diff: String, cut: Boolean, seen: () -> Unit, close: () -> Unit) {
    val reached by rememberUpdatedState(seen)
    Dialog(close, DialogProperties(usePlatformDefaultWidth = false)) {
        // Where it was scrolled to at one width says nothing at another: see the card.
        val shape = LocalConfiguration.current.let { Triple(it.screenWidthDp, it.screenHeightDp, it.fontScale) }
        val down = remember(shape, diff) { ScrollState(0) }
        LaunchedEffect(down) {
            snapshotFlow { down.maxValue != Int.MAX_VALUE && down.value >= down.maxValue }.collect { if (it) reached() }
        }
        Column(Modifier.fillMaxSize().background(kala.ground).padding(Space.page)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                // All of each path: its end is the file's name. Many of them scroll in their own place.
                Box(Modifier.weight(1f).heightIn(max = 96.dp).verticalScroll(rememberScrollState())) {
                    Text(file, style = Type.mono)
                }
                TextAction(stringResource(R.string.close), close)
            }
            if (cut) {
                Text(stringResource(R.string.not_all_shown), style = Type.footnoteStrong, color = kala.inkSecond)
            }
            DiffView(diff, file, Modifier.fillMaxWidth().weight(1f).padding(top = Space.xs), down)
        }
    }
}
