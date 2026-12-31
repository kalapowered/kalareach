// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The sheet that rises by itself when something waits, one ask after another.

package to.kala.reach.ui.asks

import to.kala.reach.design.KalaSheet
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import to.kala.reach.R
import to.kala.reach.design.Leaf
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.sheetWash
import to.kala.reach.model.Answering
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Words
import to.kala.reach.model.isOnScreen
import to.kala.reach.ui.cramped
import to.kala.reach.ui.rememberNow
import uniffi.kr_wire.AskWhat

/** Keeps the sheet on one ask until it is over, then moves to the next. */
@Composable
fun NeedsYouHost(model: AppModel, mayRise: Boolean) {
    var current by remember { mutableStateOf<String?>(null) }
    val waiting = model.asksToShow
    val held = current?.let { id ->
        // An answer on its way stays up until it is over; a failed one can be put aside.
        model.answering[id]?.takeIf { it.state != Answering.State.Failed }?.open?.takeIf { id !in model.withdrawn }
            ?: model.overtaken[id]?.open
            // What was typed into it stays with it, also while its computer is being reached.
            ?: model.asksToKeep.firstOrNull { it.id == id }
    }
    val shown = held ?: waiting.firstOrNull()?.takeIf { mayRise }
    SideEffect { current = shown?.id }
    // A sheet of its own for each: one that was dragged away stays down, also with the next in it.
    if (shown != null) key(shown.id) { NeedsYouSheet(model, shown, waiting.count { it.id != shown.id }) }
}

@Composable
private fun NeedsYouSheet(model: AppModel, open: OpenAsk, others: Int) {
    val p = kala
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val now = rememberNow()
    val res = LocalContext.current.resources
    val asked = (open.ask.what as? AskWhat.Question)?.questions?.singleOrNull()?.text
    val title = when (open.ask.what) {
        is AskWhat.Question -> asked ?: stringResource(R.string.program_has_question, open.ask.appName)
        else -> menuHeadline(open.ask.what) ?: stringResource(
            R.string.program_needs_you, open.ask.appName)
    }
    KalaSheet(
        onDismiss = { model.putOff(open.id) },
        state = sheet,
        wash = sheetWash(),
        modifier = Modifier.semantics { paneTitle = title },
        stays = true,
    ) {
        Column(Modifier.navigationBarsPadding().padding(horizontal = Space.page).testTag("needs-you")) {
            // Another question of a screen starts at its top again. A moved cursor keeps the place.
            val asked = (open.ask.what as? AskWhat.InTerminal)?.let { it.text to it.keys }
            val head = @Composable {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Space.xs)) {
                    Leaf()
                    val span = Words.span(res, now - open.ask.since.toLong())
                    Text(
                        // A question's title is the question itself, so the line above says who asks.
                        if (open.ask.what is AskWhat.Question) stringResource(
                            R.string.waiting_line, stringResource(R.string.program_asks, open.ask.appName), span)
                        else stringResource(R.string.waiting_for, span),
                        Modifier.weight(1f), style = Type.footnoteStrong, color = p.amberText,
                    )
                    if (others > 0) Text(stringResource(R.string.one_of, others + 1), style = Type.footnote, color = p.inkThird)
                }
                Text(title, Modifier.padding(top = Space.xs).semantics { heading() }, style = Type.sheetTitle)
                Text(
                    if (asked == null) askPlace(open) else stringResource(
                        R.string.asked_in, open.ask.appName, Words.folder(open.ask.folder, open.machine.home), open.machine.name),
                    style = Type.secondary, color = p.inkSecond)
            }
            val over = Overtaken(model, open)
            val what = open.ask.what
            if (what is AskWhat.Question && over == null) {
                Column(Modifier.weight(1f, fill = false)) { AskBody(model, open, compact = false, head) }
            } else Column(Modifier.weight(1f, fill = false).verticalScroll(key(open.id, asked) { rememberScrollState() })) {
                head()
                if (over != null) {
                    Text(over, Modifier.padding(vertical = Space.l), style = Type.bodyStrong)
                } else {
                    if (what is AskWhat.Permission) {
                        Text(what.title, Modifier.padding(top = Space.m), style = Type.bodyStrong)
                    }
                    AskBody(model, open, compact = false)
                }
            }
            // With the keyboard up on a phone held sideways, what is typed and Send need the room.
            if (!cramped()) FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                TextAction(stringResource(R.string.not_now), { model.putOff(open.id) })
                if (open.ask.what.isOnScreen) {
                    TextAction(stringResource(R.string.open_terminal), { model.openTerminal(open) })
                } else {
                    TextAction(stringResource(R.string.open_conversation), {
                        model.staysDown(open.id)
                        model.go(Go.Open(open.ref))
                    })
                }
            }
        }
    }
}
