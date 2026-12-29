// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The sheet that rises by itself when something waits, one ask after another.

package to.kala.reach.ui.asks

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.unit.dp
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.pluralStringResource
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
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Words
import to.kala.reach.ui.rememberNow
import uniffi.kr_wire.AskWhat

/** Keeps the sheet on one ask until it is over, then moves to the next. */
@Composable
fun NeedsYouHost(model: AppModel) {
    var current by remember { mutableStateOf<String?>(null) }
    val waiting = model.asksToShow
    val held = current?.let { id ->
        model.answering[id]?.open?.takeIf { id !in model.withdrawn }
            ?: model.overtaken[id]?.open
            ?: waiting.firstOrNull { it.id == id }
    }
    val shown = held ?: waiting.firstOrNull()
    SideEffect { current = shown?.id }
    if (shown != null) NeedsYouSheet(model, shown, waiting.count { it.id != shown.id })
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
        else -> stringResource(R.string.program_needs_you, open.ask.appName)
    }
    ModalBottomSheet(
        onDismissRequest = { model.putAside(open.id) },
        sheetState = sheet,
        containerColor = p.sheet,
        // The handle is part of the washed column, so that the light starts at the top of the sheet.
        dragHandle = null,
        modifier = Modifier.semantics { paneTitle = title },
    ) {
        Column(Modifier.background(sheetWash()).navigationBarsPadding().padding(horizontal = Space.page).testTag("needs-you")) {
            Box(
                Modifier.align(Alignment.CenterHorizontally).padding(top = Space.s, bottom = Space.m)
                    .size(36.dp, 4.dp).clip(CircleShape).background(p.fillStrong),
            )
            Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Space.xs)) {
                    Leaf()
                    Text(
                        stringResource(R.string.waiting_for, Words.span(res, now - open.ask.since.toLong())),
                        style = Type.footnoteStrong, color = p.amberText,
                    )
                }
                Text(title, Modifier.padding(top = Space.xs).semantics { heading() }, style = Type.sheetTitle)
                Text(
                    if (asked == null) askPlace(open) else stringResource(
                        R.string.asked_in, open.ask.appName, Words.folder(open.ask.folder, open.machine.home), open.machine.name),
                    style = Type.secondary, color = p.inkSecond)
                val over = Overtaken(model, open)
                if (over != null) {
                    Text(over, Modifier.padding(vertical = Space.l), style = Type.bodyStrong)
                } else {
                    val what = open.ask.what
                    if (what is AskWhat.Permission) {
                        Text(what.title, Modifier.padding(top = Space.m), style = Type.bodyStrong)
                    }
                    AskBody(model, open, compact = false)
                }
            }
            if (others > 0) {
                Text(
                    pluralStringResource(R.plurals.more_waiting, others, others),
                    Modifier.fillMaxWidth().padding(top = Space.xs), style = Type.footnote, color = p.inkThird,
                )
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                TextAction(stringResource(R.string.not_now), { model.putAside(open.id) })
                TextAction(stringResource(R.string.open_conversation), {
                    model.putAside(open.id)
                    model.go(Go.Open(open.ref))
                })
            }
        }
    }
}
