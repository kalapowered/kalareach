// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Something that waits for an answer: what, where, the exact command or change, and Allow and Deny,
// or a question with its choices and a field for something else.

package to.kala.reach.ui.asks

import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Leaf
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.washBrush
import to.kala.reach.model.Answering
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Words
import to.kala.reach.push.Unlock
import to.kala.reach.ui.session.DiffView
import uniffi.kr_wire.Answer
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.Question
import uniffi.kr_wire.QuestionReply

/** The longest question that the card takes as its headline. */
private const val HEADLINE = 140

/** The card at the bottom of a conversation: as small as it can be. */
@Composable
fun AskCard(model: AppModel, open: OpenAsk, modifier: Modifier = Modifier) {
    val p = kala
    Column(
        modifier
            .fillMaxWidth()
            .padding(horizontal = Space.s)
            .clip(RoundedCornerShape(Radius.block))
            .background(p.surface)
            .background(washBrush())
            .padding(start = Space.m, end = Space.m, top = Space.s, bottom = Space.xxs)
            .testTag("ask-card"),
    ) {
        Overtaken(model, open)?.let {
            Text(it, style = Type.secondaryStrong, modifier = Modifier.padding(vertical = Space.s))
            return@Column
        }
        val what = open.ask.what
        val line = when (what) {
            is AskWhat.Permission -> stringResource(R.string.program_wants, open.ask.appName, what.title.replaceFirstChar { it.lowercase() })
            // A short question is its own headline.
            is AskWhat.Question -> what.questions.singleOrNull()?.text?.takeIf { it.length <= HEADLINE }
                ?: stringResource(R.string.program_asks, open.ask.appName)
            else -> stringResource(R.string.program_needs_you, open.ask.appName)
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Space.xs)) {
            Leaf()
            Text(line, style = Type.secondaryStrong, maxLines = if (what is AskWhat.Question) 4 else 2, overflow = TextOverflow.Ellipsis)
        }
        AskBody(model, open, compact = true)
    }
}

/** The words for an ask that somebody else answered first, or null. */
@Composable
fun Overtaken(model: AppModel, open: OpenAsk): String? {
    val over = model.overtaken[open.id] ?: return null
    return over.by?.let { stringResource(R.string.already_answered_by, it, over.reply) }
        ?: stringResource(R.string.already_answered_there, over.reply)
}

/** The command or the question, and the buttons. */
@Composable
fun AskBody(model: AppModel, open: OpenAsk, compact: Boolean) {
    when (val what = open.ask.what) {
        is AskWhat.Permission -> Permission(model, open, what, compact)
        is AskWhat.Question -> Questions(model, open, what.questions, compact)
        is AskWhat.InTerminal -> {
            Text(what.text, style = Type.secondary, modifier = Modifier.padding(vertical = Space.xs))
            KalaButton(
                stringResource(R.string.open_terminal),
                {
                    model.wantTerminal = open.ref
                    model.putAside(open.id)
                    model.go(Go.Open(open.ref))
                },
                Modifier.fillMaxWidth(), height = 48.dp,
            )
        }
        AskWhat.Unknown -> Text(
            stringResource(R.string.answer_on_computer), style = Type.secondary,
            modifier = Modifier.padding(vertical = Space.xs))
    }
}

@Composable
private fun Permission(model: AppModel, open: OpenAsk, what: AskWhat.Permission, compact: Boolean) {
    val p = kala
    val activity = LocalActivity.current
    val answering = model.answering[open.id]
    var more by remember(open.id) { mutableStateOf(false) }
    var say by remember(open.id) { mutableStateOf<String?>(null) }
    val allowTitle = stringResource(R.string.allow_title)

    fun allow(always: String?) {
        val send = { model.answer(open, Answer.Allow(always)) }
        if (model.prefs.unlockBeforeAllow && activity != null) {
            Unlock.confirm(activity, allowTitle, what.detail, then = send)
        } else {
            send()
        }
    }

    if (what.detail.isNotBlank()) {
        // In full; a long one scrolls inside its own place.
        if (compact) {
            Box(Modifier.fillMaxWidth().heightIn(max = 112.dp).verticalScroll(rememberScrollState()).padding(vertical = 6.dp)) {
                Text(what.detail, style = Type.mono)
            }
        } else {
            CodeBlock(Modifier.fillMaxWidth().padding(vertical = Space.xs).heightIn(max = 200.dp), scroll = false) {
                Box(Modifier.verticalScroll(rememberScrollState())) {
                    Text(what.detail, style = Type.mono, color = p.blockText)
                }
            }
        }
    }
    what.diff?.takeIf { it.isNotBlank() }?.let { diff ->
        DiffView(diff, Modifier.fillMaxWidth().heightIn(max = if (compact) 160.dp else 260.dp).padding(bottom = Space.xs))
    }
    if (!compact) {
        what.why?.takeIf { it.isNotBlank() }?.let {
            Text("“$it”", style = Type.secondary, color = p.inkSecond, modifier = Modifier.padding(bottom = Space.s))
        }
    }
    Failure(answering)
    say?.let { text ->
        OutlinedTextField(
            text, { say = it },
            Modifier.fillMaxWidth().testTag("say"),
            placeholder = { Text(stringResource(R.string.tell_instead_hint)) },
        )
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
            TextAction(stringResource(R.string.cancel), { say = null })
            TextAction(stringResource(R.string.send), { model.answer(open, Answer.Deny(text.trim())); say = null }, enabled = text.isNotBlank())
        }
        return
    }
    val sending = answering?.state == Answering.State.Sending
    val done = answering?.state == Answering.State.Done
    Row(horizontalArrangement = Arrangement.spacedBy(Space.xs), modifier = Modifier.fillMaxWidth()) {
        val height = if (compact) 48.dp else 54.dp
        val denied = done && answering?.allows == false
        val allowed = done && answering?.allows == true
        KalaButton(
            stringResource(if (denied) R.string.denied else R.string.deny),
            { model.answer(open, Answer.Deny(null)) },
            Modifier.weight(1f).testTag("deny"), kind = ButtonKind.Quiet, height = height,
            enabled = !sending && !done, icon = if (denied) Icons.Rounded.Check else null,
        )
        KalaButton(
            stringResource(if (allowed) R.string.allowed else if (sending && answering?.allows == true) R.string.sending else R.string.allow),
            { allow(null) },
            Modifier.weight(1f).testTag("allow"), height = height,
            enabled = !sending && !done, icon = if (allowed) Icons.Rounded.Check else null,
        )
    }
    Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
        TextAction(stringResource(R.string.more), { more = true }, color = p.inkSecond, enabled = !sending && !done)
        DropdownMenu(more, { more = false }) {
            for (choice in what.always) {
                // The detail says for how long and where, which the name alone may not.
                DropdownMenuItem({
                    Column {
                        Text(choice.name)
                        if (choice.detail.isNotBlank()) Text(choice.detail, style = Type.footnote, color = p.inkThird)
                    }
                }, { more = false; allow(choice.id) })
            }
            DropdownMenuItem({ Text(stringResource(R.string.tell_instead)) }, { more = false; say = "" })
        }
    }
}

@Composable
private fun Failure(answering: Answering?) {
    if (answering?.state != Answering.State.Failed) return
    Text(
        answering.problem.orEmpty(),
        Modifier.padding(vertical = Space.xxs).semantics { liveRegion = LiveRegionMode.Polite },
        style = Type.footnoteStrong, color = kala.danger,
    )
}

/** One or more questions: choices, a field for something else, and Send. */
@Composable
private fun Questions(model: AppModel, open: OpenAsk, questions: List<Question>, compact: Boolean) {
    val picked = remember(open.id) { mutableStateMapOf<String, Set<String>>() }
    val typed = remember(open.id) { mutableStateMapOf<String, String>() }
    val answering = model.answering[open.id]
    val activity = LocalActivity.current
    val context = LocalContext.current
    Column(Modifier.heightIn(max = if (compact) 260.dp else 420.dp).verticalScroll(rememberScrollState())) {
        for (q in questions) {
            // A single question is already the headline of the sheet, and of the card if it is short.
            if (questions.size > 1 || compact && q.text.length > HEADLINE) {
                Text(
                    q.text,
                    Modifier.padding(top = Space.xs, bottom = Space.xxs).semantics { heading() },
                    style = if (compact) Type.bodyStrong else Type.title,
                )
            }
            for (choice in q.choices) {
                val on = choice.id in picked[q.id].orEmpty()
                val row = if (q.many) {
                    Modifier.toggleable(on, role = Role.Checkbox) {
                        picked[q.id] = if (it) picked[q.id].orEmpty() + choice.id else picked[q.id].orEmpty() - choice.id
                    }
                } else {
                    Modifier.selectable(on, role = Role.RadioButton) {
                        picked[q.id] = setOf(choice.id)
                        typed.remove(q.id)
                    }
                }
                Row(row.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                    if (q.many) Checkbox(on, null) else RadioButton(on, null)
                    Column(Modifier.padding(start = Space.s)) {
                        Text(choice.name, style = Type.body)
                        if (choice.detail.isNotBlank()) Text(choice.detail, style = Type.footnote, color = kala.inkThird)
                    }
                }
                HorizontalDivider(color = kala.lineSoft)
            }
            if (q.free || q.choices.isEmpty()) {
                OutlinedTextField(
                    typed[q.id].orEmpty(),
                    {
                        typed[q.id] = it
                        if (!q.many && it.isNotEmpty()) picked.remove(q.id)
                    },
                    Modifier.fillMaxWidth().padding(vertical = Space.xs).testTag("free-${q.id}"),
                    placeholder = { Text(stringResource(if (q.choices.isEmpty()) R.string.type_answer else R.string.something_else)) },
                    visualTransformation = if (q.secret) PasswordVisualTransformation() else VisualTransformation.None,
                )
            }
        }
    }
    Failure(answering)
    val complete = questions.all { !picked[it.id].isNullOrEmpty() || !typed[it.id].isNullOrBlank() }
    val done = answering?.state == Answering.State.Done
    KalaButton(
        stringResource(
            when {
                done -> R.string.sent
                answering?.state == Answering.State.Sending -> R.string.sending
                complete -> R.string.send_answer
                else -> R.string.choose_answer
            }),
        {
            val replies = questions.map { q ->
                QuestionReply(q.id, q.choices.map { it.id }.filter { it in picked[q.id].orEmpty() }, typed[q.id]?.trim()?.ifEmpty { null })
            }
            val send = { model.answer(open, Answer.Replies(replies)) }
            if (model.prefs.unlockBeforeAllow && activity != null) {
                Unlock.confirm(activity, context.getString(R.string.answer_title), open.ask.appName, then = send)
            } else {
                send()
            }
        },
        Modifier.fillMaxWidth().padding(top = Space.xs).testTag("send-answer"),
        enabled = complete && answering?.state != Answering.State.Sending && !done,
        height = if (compact) 48.dp else 54.dp,
    )
}

/** Where it comes from: "In ~/work/shop on Studio Mac". */
@Composable
fun askPlace(open: OpenAsk): String =
    stringResource(R.string.in_folder_on, Words.folder(open.ask.folder, open.machine.home), open.machine.name)
