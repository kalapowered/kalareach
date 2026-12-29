// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Something in a program's terminal that waits for a key and that only the screen explains: that piece
// of the screen as it is, and the keys to press on it.

package to.kala.reach.ui.asks

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.OpenAsk
import uniffi.kr_wire.AskWhat

/** The arrows, which stay together. The keys that answer come before them, those that end after. */
private val ARROWS = listOf(
    Triple("up", Icons.Rounded.ArrowUpward, R.string.up),
    Triple("down", Icons.Rounded.ArrowDownward, R.string.down),
    Triple("left", Icons.AutoMirrored.Rounded.ArrowBack, R.string.left),
    Triple("right", Icons.AutoMirrored.Rounded.ArrowForward, R.string.right),
)
private val ENDS = mapOf("tab" to "Tab", "space" to "Space", "esc" to "Esc", "enter" to "Enter")

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ScreenPiece(model: AppModel, open: OpenAsk, what: AskWhat.InTerminal, compact: Boolean) {
    val press = model.keys[open.id]
    val sending = press != null && press.refused == null
    // A new picture has to rest like a new card: the tap may have been meant for the one before.
    val still = remember(open.id, what.seen) { Still() }
    val down = rememberScrollState()
    // What waits is at the bottom.
    LaunchedEffect(what.seen, down.maxValue) { down.scrollTo(down.maxValue) }
    Column(Modifier.fillMaxWidth()) {
        Text(what.text, Modifier.padding(top = Space.xxs), style = Type.bodyStrong, maxLines = 2, overflow = TextOverflow.Ellipsis)
        CodeBlock(Modifier.padding(top = Space.xs).fillMaxWidth().heightIn(max = if (compact) 176.dp else 240.dp)) {
            Text(what.rows.joinToString("\n"), Modifier.verticalScroll(down), style = Type.monoSmall, softWrap = false)
        }
        FlowRow(
            Modifier.fillMaxWidth().padding(top = Space.xs).watched(still),
            horizontalArrangement = Arrangement.spacedBy(Space.xs),
            verticalArrangement = Arrangement.spacedBy(Space.xs),
        ) {
            @Composable
            fun Key(key: String, label: String) = KalaButton(
                label,
                { if (still.counts()) model.press(open, key, what.seen) },
                Modifier.widthIn(min = 48.dp),
                kind = if (key == "enter") ButtonKind.Primary else ButtonKind.Quiet,
                height = 48.dp,
                enabled = !sending,
            )
            for (key in what.keys.filter { key -> key !in ENDS && ARROWS.none { it.first == key } }) Key(key, key)
            val arrows = ARROWS.filter { it.first in what.keys }
            if (arrows.isNotEmpty()) {
                Row(horizontalArrangement = Arrangement.spacedBy(Space.xxs)) {
                    for ((key, icon, name) in arrows) {
                        IconAction(
                            icon, stringResource(name), { if (still.counts()) model.press(open, key, what.seen) },
                            ground = kala.fillStrong, tint = if (sending) kala.inkThird else kala.ink, enabled = !sending,
                        )
                    }
                }
            }
            for ((key, label) in ENDS) if (key in what.keys) Key(key, label)
        }
        press?.refused?.let {
            Text(it, Modifier.padding(top = Space.xs), style = Type.footnote, color = kala.danger)
        }
        // The sheet has this at its foot.
        if (compact) {
            TextAction(
                stringResource(R.string.open_terminal), { model.openTerminal(open) },
                Modifier.align(Alignment.End),
            )
        }
    }
}
