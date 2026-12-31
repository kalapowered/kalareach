// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the end of a conversation says while nothing else moves: a program is starting, or an agent
// works. Without it a tap on Start, or a long think, looks as if nothing happens.

package to.kala.reach.ui.session

import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.Box
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import java.time.LocalDate
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Motion
import to.kala.reach.design.Signal
import to.kala.reach.design.SignalMark
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.Words
import to.kala.reach.ui.rememberNow

/**
 * A program that was started and isn't ready. Some ask something first, and only the terminal shows
 * that, so after a while ([late]) the way there is offered.
 */
@Composable
fun StartingLine(name: String, late: Boolean, openTerminal: () -> Unit) {
    Column(
        Modifier.fillMaxWidth().padding(start = Space.page, end = Space.page, top = Space.l, bottom = Space.xs),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(Space.s),
    ) {
        Turning(stringResource(R.string.starting_named, name), Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        AnimatedVisibility(late, enter = fadeIn(tween(Motion.REDUCED_MS))) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(Space.s),
            ) {
                Text(
                    stringResource(R.string.answer_in_terminal_first),
                    style = Type.secondary, color = kala.inkThird, textAlign = TextAlign.Center,
                )
                KalaButton(
                    stringResource(R.string.open_terminal), openTerminal, Modifier.testTag("starting-terminal"),
                    kind = ButtonKind.Quiet, height = 44.dp, style = Type.secondaryStrong,
                )
            }
        }
    }
}

/** "Claude Code is working · 12 s", counting. */
@Composable
fun WorkingLine(name: String, since: ULong) {
    val res = LocalContext.current.resources
    val now = rememberNow()
    Turning(
        stringResource(R.string.program_working, name, Words.span(res, now - since.toLong())),
        Modifier.padding(horizontal = Space.page),
    )
}

/** "08:13" above the first row of another ten minutes, or, in colour, "New since 08:07" above what is [new]. */
@Composable
fun MomentLine(at: Long, today: LocalDate, new: Boolean, modifier: Modifier = Modifier) {
    Text(
        Words.moment(LocalContext.current, at, today, new),
        // It belongs to what stands below it.
        modifier.fillMaxWidth().padding(start = Space.page, end = Space.page, top = Space.m, bottom = Space.xs)
            .testTag(if (new) "new-since" else "time").semantics { if (new) heading() },
        style = Type.footnote, color = if (new) kala.sageText else kala.inkThird, textAlign = TextAlign.Center,
    )
}

/** A line with the mark that turns, read as one. */
@Composable
private fun Turning(words: String, modifier: Modifier) {
    Row(
        modifier.semantics(mergeDescendants = true) {},
        verticalAlignment = Alignment.CenterVertically,
        // On the grid of the tool rows above it: the mark where their sign is, the words under theirs.
        horizontalArrangement = Arrangement.spacedBy(Space.s),
    ) {
        Box(Modifier.size(18.dp), contentAlignment = Alignment.Center) { SignalMark(Signal.Working, null) }
        Text(words, style = Type.secondary, color = kala.inkSecond)
    }
}
