// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A page of a program that somebody opened to read, such as its usage. Nothing waits for an answer.

package to.kala.reach.ui.asks

import android.os.SystemClock
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.ParagraphStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.LineHeightStyle
import androidx.compose.ui.text.style.TextIndent
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import to.kala.reach.R
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.fadeBottom
import to.kala.reach.design.fadeTop
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.OpenAsk
import to.kala.reach.ui.session.openLink
import uniffi.kr_wire.AskWhat

/** What shows more of a page, in twos: both of them stand there, so that neither moves under the finger. */
private val TURNS = listOf(
    listOf(
        Triple("left", Icons.AutoMirrored.Rounded.ArrowBack, R.string.previous_tab),
        Triple("right", Icons.AutoMirrored.Rounded.ArrowForward, R.string.next_tab),
    ),
    listOf(
        Triple("pageup", Icons.Rounded.KeyboardArrowUp, R.string.page_up),
        Triple("pagedown", Icons.Rounded.KeyboardArrowDown, R.string.page_down),
    ),
)

/** How wide a letter of the terminal's font is, by its height. */
private const val LETTER = 0.6f

private const val INDENT = 8

/** Milliseconds in which a key brings another part of the page: as long as the app waits for the computer. */
private const val TURNS_WITHIN = 20_000L

/** From one row to the next it is as far as from line to line inside a row. */
private val EVEN = LineHeightStyle(LineHeightStyle.Alignment.Center, LineHeightStyle.Trim.None)

@Composable
internal fun PageCard(model: AppModel, open: OpenAsk, what: AskWhat.InTerminal, name: String, modifier: Modifier = Modifier) {
    val p = kala
    val shape = RoundedCornerShape(Radius.block)
    val press = model.keys[open.id]
    val sending = press != null && press.refused == null
    // Another part of it begins at its top; one whose numbers change stays where it is read.
    val scroll = remember(name) { ScrollState(0) }
    var turned by remember { mutableLongStateOf(0) }
    LaunchedEffect(what.seen) {
        // What changes long after a key isn't the key's doing: at the end of a page it does nothing.
        if (SystemClock.elapsedRealtime() - turned < TURNS_WITHIN) scroll.scrollTo(0)
        turned = 0
    }
    fun send(key: String) {
        turned = SystemClock.elapsedRealtime()
        model.press(open, key, what.seen)
    }
    Column(
        modifier.fillMaxWidth().padding(horizontal = Space.s).clip(shape).background(p.surface).border(1.dp, p.line, shape)
            .padding(horizontal = Space.m, vertical = Space.s).testTag("page-card"),
    ) {
        Text(name, Modifier.semantics { heading() }, style = Type.bodyStrong)
        val height = LocalConfiguration.current.screenHeightDp.dp
        CodeBlock(
            Modifier.padding(top = Space.xs).fillMaxWidth().weight(1f, fill = false).heightIn(max = height * 0.42f), scroll = false,
        ) {
            PageRows(
                what.rows, { openLink(model, open.ref, it) },
                Modifier.fillMaxWidth().fadeTop(scroll.canScrollBackward).fadeBottom(scroll.canScrollForward)
                    .nestedScroll(remember { Stays() }).verticalScroll(scroll).testTag("page-rows"),
            )
        }
        // On a phone held sideways every line of the page counts.
        val low = height < 480.dp
        val openTerminal = @Composable { modifier: Modifier ->
            TextAction(stringResource(R.string.open_terminal), { model.openTerminal(open) }, modifier)
        }
        // With large text on a narrow phone "Close" has a line of its own.
        FlowRow(
            Modifier.fillMaxWidth().padding(top = Space.xs), Arrangement.spacedBy(Space.xxs), Arrangement.spacedBy(Space.xxs),
            Alignment.CenterVertically,
        ) {
            for (two in TURNS) {
                if (two.none { it.first in what.keys }) continue
                for ((key, icon, label) in two) {
                    val there = key in what.keys && !sending
                    IconAction(
                        icon, stringResource(label), { send(key) },
                        ground = p.fillStrong, tint = if (there) p.ink else p.inkThird, enabled = there,
                    )
                }
            }
            KalaButton(stringResource(R.string.close), { send("esc") }, Modifier.weight(1f), enabled = !sending, height = 48.dp)
            if (low) openTerminal(Modifier)
        }
        press?.refused?.let {
            Text(
                it, Modifier.padding(top = Space.xs).semantics { liveRegion = LiveRegionMode.Polite },
                style = Type.footnote, color = p.danger,
            )
        }
        if (!low) openTerminal(Modifier.align(Alignment.End))
    }
}

/** Each row is a whole paragraph, and where it breaks it goes on below its own first letter, if that leaves room. */
@Composable
private fun PageRows(rows: List<String>, onLink: (String) -> Unit, modifier: Modifier) {
    val text = remember(rows) {
        buildAnnotatedString {
            for (row in rows) {
                val indent = (row.length - row.trimStart(' ').length).coerceAtMost(INDENT)
                withStyle(ParagraphStyle(textIndent = TextIndent(0.sp, (indent * LETTER).em), lineHeightStyle = EVEN)) {
                    appendRow(row, onLink)
                    // Keeps the rows apart for who copies them, and for a screen reader. A new line would
                    // make an empty one.
                    append(' ')
                }
            }
        }
    }
    SelectionContainer(modifier) { Text(text, style = Type.monoSmall) }
}
