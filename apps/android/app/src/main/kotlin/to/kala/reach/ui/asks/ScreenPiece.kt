// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Something in a program's terminal that waits for a key and that only the screen explains: that piece
// of the screen as it is, and the keys to press on it, or a button for each choice of its numbered menu.

package to.kala.reach.ui.asks

import androidx.compose.foundation.background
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
import androidx.compose.foundation.shape.RoundedCornerShape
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.pressable
import to.kala.reach.model.AppModel
import to.kala.reach.model.OpenAsk
import uniffi.kr_core.MenuChoice
import uniffi.kr_core.menuChoices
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
    val choices = remember(what.seen, what.rows, what.keys) { menuChoices(what.rows, what.keys) }
    // What waits is at the bottom; with its choices on buttons, what matters is the question above them.
    LaunchedEffect(what.seen, down.maxValue) { down.scrollTo(if (choices.isEmpty()) down.maxValue else 0) }
    Column(Modifier.fillMaxWidth()) {
        if (what.text.isNotEmpty()) {
            Text(
                what.text, Modifier.padding(top = Space.xxs), style = Type.bodyStrong, maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        CodeBlock(Modifier.padding(top = Space.xs).fillMaxWidth().heightIn(max = if (compact) 176.dp else 240.dp)) {
            Text(what.rows.joinToString("\n"), Modifier.verticalScroll(down), style = Type.monoSmall, softWrap = false)
        }
        Column(Modifier.fillMaxWidth().padding(top = Space.xs).watched(still), Arrangement.spacedBy(Space.xs)) {
            val press = { key: String -> if (still.counts()) model.press(open, key, what.seen) }
            for (choice in choices) Choice(choice, enabled = !sending) { press(choice.key) }
            val keys = what.keys.filter { key -> choices.none { it.key == key } }
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(Space.xs),
                verticalArrangement = Arrangement.spacedBy(Space.xs),
            ) {
                @Composable
                fun Key(key: String, label: String) = KalaButton(
                    label,
                    { press(key) },
                    Modifier.widthIn(min = 48.dp),
                    // Under a menu's choices none stands out.
                    kind = if (key == "enter" && choices.isEmpty()) ButtonKind.Primary else ButtonKind.Quiet,
                    height = 48.dp,
                    enabled = !sending,
                )
                for (key in keys.filter { key -> key !in ENDS && ARROWS.none { it.first == key } }) Key(key, key)
                val arrows = ARROWS.filter { it.first in keys }
                if (arrows.isNotEmpty()) {
                    Row(horizontalArrangement = Arrangement.spacedBy(Space.xxs)) {
                        for ((key, icon, name) in arrows) {
                            IconAction(
                                icon, stringResource(name), { press(key) },
                                ground = kala.fillStrong, tint = if (sending) kala.inkThird else kala.ink,
                                enabled = !sending,
                            )
                        }
                    }
                }
                for ((key, label) in ENDS) if (key in keys) Key(key, label)
            }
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

/** A choice of the menu, by its words; it presses the digit that stands before it on the screen. */
@Composable
private fun Choice(choice: MenuChoice, enabled: Boolean, choose: () -> Unit) {
    Column(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(Radius.small))
            .background(kala.fillStrong)
            .pressable(choose, enabled = enabled)
            .heightIn(min = 48.dp)
            .padding(horizontal = Space.s, vertical = Space.xs),
        Arrangement.Center,
    ) {
        Text(choice.label, style = Type.secondaryStrong, color = if (enabled) kala.ink else kala.inkThird)
        if (choice.detail.isNotEmpty()) Text(choice.detail, style = Type.footnote, color = kala.inkSecond)
    }
}
