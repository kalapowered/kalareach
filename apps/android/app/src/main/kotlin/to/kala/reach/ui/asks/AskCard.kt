// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Something that waits for an answer: what, where, the exact command or change, and Allow and Deny,
// or a question with its choices and a field for something else.

package to.kala.reach.ui.asks

import androidx.compose.foundation.gestures.animateScrollBy
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import kotlin.math.roundToInt
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch
import to.kala.reach.design.fadeBottom
import to.kala.reach.design.fadeTop
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.offset
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.IconAction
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
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Words
import to.kala.reach.model.isOnScreen
import to.kala.reach.ui.rememberAfterTyping
import to.kala.reach.ui.session.DiffView
import to.kala.reach.ui.session.Markdown
import to.kala.reach.ui.session.losesNothing
import to.kala.reach.ui.session.openLink
import to.kala.reach.ui.session.reachedEnd
import uniffi.kr_wire.Answer
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.DetailIs
import uniffi.kr_wire.Os
import uniffi.kr_wire.Question
import uniffi.kr_wire.QuestionReply
import to.kala.reach.design.MakesWay

/** Whether the card can show a question as its headline, which has no place to scroll. */
private fun headline(text: String) = text.length <= 140 && text.count { it == '\n' } < 3

/** The card at the bottom of a conversation: as small as it can be. [waiting] counts it too. */
@Composable
fun AskCard(model: AppModel, open: OpenAsk, waiting: Int, modifier: Modifier = Modifier) {
    val page = open.ask.what as? AskWhat.InTerminal
    page?.page?.let { return key(open.id) { PageCard(model, open, page, it, modifier) } }
    val p = kala
    val shape = RoundedCornerShape(Radius.block)
    Column(
        modifier
            .fillMaxWidth()
            .padding(horizontal = Space.s)
            .clip(shape)
            .background(p.surface)
            // Over the dark surface the wash turns olive; the amber border says it needs you.
            .then(if (p.dark) Modifier else Modifier.background(washBrush()))
            .border(1.dp, p.amber.copy(alpha = 0.55f), shape)
            .padding(start = Space.m, end = Space.m, top = Space.s, bottom = Space.s)
            .testTag("ask-card"),
    ) {
        Overtaken(model, open)?.let {
            Text(it, style = Type.secondaryStrong, modifier = Modifier.padding(vertical = Space.xxs))
            return@Column
        }
        val what = open.ask.what
        val line = when (what) {
            is AskWhat.Permission -> stringResource(R.string.program_wants, open.ask.appName, what.title.replaceFirstChar { it.lowercase() })
            is AskWhat.Question -> stringResource(R.string.program_asks, open.ask.appName)
            else -> stringResource(R.string.program_needs_you, open.ask.appName)
        }
        val menu = remember(what) { menuHeadline(what) }
        val head: @Composable () -> Unit = {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Space.xs)) {
                Leaf()
                // What an answer is for is never cut: it may name a server, a tool or a long path. The card scrolls.
                Text(menu ?: line, Modifier.weight(1f), style = Type.secondaryStrong)
                if (waiting > 1) Text(stringResource(R.string.one_of, waiting), style = Type.footnote, color = p.inkThird)
            }
            // A short question is the headline, in full: what is asked has to be there before it is answered.
            (what as? AskWhat.Question)?.questions?.singleOrNull()?.text?.takeIf(::headline)?.let {
                Text(it, Modifier.padding(top = Space.xxs), style = Type.bodyStrong)
            }
        }
        if (what !is AskWhat.Question) head()
        AskBody(model, open, compact = true, head)
    }
}

/** The words for an ask that somebody else answered first, or null. */
@Composable
fun Overtaken(model: AppModel, open: OpenAsk): String? {
    val over = model.overtaken[open.id] ?: return null
    // A secret is not said again.
    val secret = (open.ask.what as? AskWhat.Question)?.questions?.any { it.secret } == true
    return over.by?.let {
        if (secret) stringResource(R.string.already_answered_by_secret, it)
        else stringResource(R.string.already_answered_by, it, over.reply)
    } ?: if (secret) stringResource(R.string.already_answered_there_secret)
    else stringResource(R.string.already_answered_there, over.reply)
}

/** The command or the question, and the buttons. What questions stand under, [head], scrolls with them. */
@Composable
fun ColumnScope.AskBody(model: AppModel, open: OpenAsk, compact: Boolean, head: @Composable () -> Unit = {}) {
    // Another ask in the same place starts fresh: nothing scrolled, typed or half tapped is its.
    key(open.id) { Asked(model, open, compact, head) }
}

@Composable
private fun ColumnScope.Asked(model: AppModel, open: OpenAsk, compact: Boolean, head: @Composable () -> Unit) {
    when (val what = open.ask.what) {
        is AskWhat.Permission -> Permission(model, open, what, compact)
        is AskWhat.Question -> Questions(model, open, what.questions, compact, head)
        is AskWhat.InTerminal -> if (what.isOnScreen) ScreenPiece(model, open, what, compact) else {
            if (what.text.isNotBlank()) {
                Text(what.text, style = Type.secondary, modifier = Modifier.padding(top = Space.xs))
            }
            Text(
                stringResource(R.string.only_in_terminal, open.ask.appName), style = Type.secondary,
                color = kala.inkSecond, modifier = Modifier.padding(vertical = Space.xs))
            InTerminalButton(model, open)
        }
        AskWhat.Unknown -> InTerminalButton(model, open)
    }
}

@Composable
private fun InTerminalButton(model: AppModel, open: OpenAsk) {
    KalaButton(
        stringResource(R.string.open_terminal), { model.openTerminal(open) },
        Modifier.fillMaxWidth(), height = 48.dp,
    )
}

@Composable
private fun Permission(model: AppModel, open: OpenAsk, what: AskWhat.Permission, compact: Boolean) {
    val p = kala
    val answering = model.answering[open.id]
    var more by remember(open.id) { mutableStateOf(false) }
    val work = remember(open.id) { model.work(open) }

    // No fingerprint here: only an unlocked phone shows the app, and whoever has it could as well
    // type into the terminal. A notification's Allow still asks.
    fun allow(always: String?) = model.answer(open, Answer.Allow(always))
    val still = remember(open.id) { Still() }

    // Nobody allows what they can't read: not what was cut, and not before the end of what
    // scrolls has been on screen.
    val diff = what.diff?.takeIf { it.isNotBlank() }
    // A change that has to be seen and comes with nothing to show can't be allowed from here.
    val blind = open.ask.seeFirst && diff == null
    val cut = open.ask.partlyShown || blind
    // Read at one width and text size is not read at another: when the phone is turned, the lines
    // wrap anew, and the same place may be past what was never on screen.
    val shape = LocalConfiguration.current.let { Triple(it.screenWidthDp, it.screenHeightDp, it.fontScale) }
    val detail = remember(shape, what.detail) { ScrollState(0) }
    val changes = remember(shape, diff) { LazyListState() }
    var read by remember(shape, what.detail, diff) { mutableStateOf(false) }
    var readInFull by remember(shape, diff) { mutableStateOf(false) }
    var inFull by remember { mutableStateOf(false) }
    LaunchedEffect(detail, changes, open.ask.seeFirst, open.ask.changed) {
        snapshotFlow {
            seenEnough(
                what.detail.isBlank() || detail.reachedEnd,
                diff == null || changes.reachedEnd || readInFull,
                open.ask.seeFirst,
                open.ask.changed,
            )
        }.collect { if (it) read = true }
    }

    // The file of a change that is inside the session's folder is named from that folder on. A command stays as it is.
    val inside = diff?.takeIf { what.detailIs != DetailIs.COMMAND && what.detailIs != DetailIs.TEXT }?.let { fromFolder(what.detail, open.ask.folder, open.machine.home, open.machine.os == Os.WINDOWS) }
    if (inside != null) {
        Box(Modifier.padding(vertical = Space.xs).heightIn(max = if (compact) 128.dp else 200.dp).verticalScroll(detail)) {
            Text(inside, style = Type.mono, color = p.ink)
        }
    } else if (what.detailIs == DetailIs.TEXT && what.detail.isNotBlank()) {
        // A plan, say, is prose to be read: it is set as prose, with the room to read it in. One line
        // stays as it came, and so does what would lose a word or a sign of a path by that.
        val set = remember(what.detail) { '\n' in what.detail.trim() && losesNothing(what.detail) }
        val room = (LocalConfiguration.current.screenHeightDp * 2 / 5).dp
        Box(
            Modifier.fillMaxWidth().padding(vertical = Space.xs).heightIn(max = room)
                .clip(RoundedCornerShape(Radius.card)).background(p.surface)
                .fadeTop(detail.canScrollBackward).fadeBottom(detail.canScrollForward)
                .verticalScroll(detail).padding(Space.m),
        ) {
            if (set) Markdown(what.detail, whole = true, onLink = { openLink(model, open.ref, it) })
            else Text(what.detail.trim(), style = Type.body, color = p.ink)
        }
    } else if (what.detail.isNotBlank()) {
        // In full; a long one scrolls inside its own place.
        CodeBlock(
            Modifier.fillMaxWidth().padding(vertical = Space.xs).heightIn(max = if (compact) 128.dp else 200.dp),
            scroll = false,
        ) {
            Box(Modifier.fadeTop(detail.canScrollBackward).fadeBottom(detail.canScrollForward).verticalScroll(detail)) {
                Text(what.detail, style = Type.mono, color = p.blockText)
            }
        }
    }
    if (open.ask.changed.isNotEmpty()) {
        Text(open.ask.changed, Modifier.padding(bottom = Space.xxs), style = Type.footnoteStrong, color = p.inkSecond)
    }
    if (diff != null) {
        DiffView(
            diff, what.detail,
            Modifier.fillMaxWidth().heightIn(max = if (compact) 160.dp else 260.dp)
                .clickable(onClickLabel = stringResource(if (cut) R.string.open else R.string.show_all), role = Role.Button) {
                    inFull = true
                },
            changes,
        )
        // More than fits here, or the computer sent only its start: say so, and open what there is.
        val more by remember(changes) { derivedStateOf { changes.canScrollForward || changes.canScrollBackward } }
        when {
            cut -> Text(
                stringResource(R.string.not_all_shown), Modifier.padding(vertical = Space.xs),
                style = Type.footnoteStrong, color = p.inkSecond,
            )
            more -> TextAction(stringResource(R.string.show_all_changes), { inFull = true })
            else -> Spacer(Modifier.height(Space.xs))
        }
        if (inFull) FullChange(what.detail, diff, cut, seen = { readInFull = true }, close = { inFull = false })
    }
    if (!compact) {
        what.why?.takeIf { it.isNotBlank() }?.let {
            Text("“$it”", style = Type.secondary, color = p.inkSecond, modifier = Modifier.padding(bottom = Space.s))
        }
    }
    val hint = when {
        blind -> R.string.not_all_shown
        cut -> if (diff == null) R.string.not_all_shown else null
        !read -> R.string.scroll_to_allow
        else -> null
    }
    val scope = rememberCoroutineScope()
    if (hint == R.string.scroll_to_allow) {
        // What stands at the edge may be an empty line, and then nothing else shows that more follows.
        TextAction(
            stringResource(hint),
            {
                scope.launch {
                    // A step keeps the last rows in view, and the last one goes to the very end.
                    if (!detail.reachedEnd) {
                        val left = detail.maxValue - detail.value
                        detail.animateScrollBy(if (left <= detail.viewportSize) left.toFloat() else detail.viewportSize * 0.8f)
                    } else {
                        val room = changes.layoutInfo
                        val last = room.visibleItemsInfo.lastOrNull()?.index == room.totalItemsCount - 1
                        changes.animateScrollBy(room.viewportSize.height * if (last) 1f else 0.8f)
                    }
                }
            },
            icon = Icons.Rounded.ArrowDownward,
        )
    } else if (hint != null) {
        Text(stringResource(hint), Modifier.padding(bottom = Space.xs), style = Type.footnoteStrong, color = p.inkSecond)
    }
    Failure(answering)
    val afterTyping = rememberAfterTyping()
    work.say?.let { text ->
        // Send stays in reach while the field grows, and while the keyboard comes.
        val below = remember { BringIntoViewRequester() }
        var tall by remember { mutableIntStateOf(0) }
        val keyboard = WindowInsets.ime
        val density = LocalDensity.current
        LaunchedEffect(tall) {
            snapshotFlow { keyboard.getBottom(density) }.collectLatest {
                // Once the room is as small as the keyboard has made it.
                withFrameNanos {}
                below.bringIntoView()
            }
        }
        OutlinedTextField(
            text, { work.say = it },
            Modifier.fillMaxWidth().onSizeChanged { tall = it.height }.testTag("say"),
            placeholder = { Text(stringResource(R.string.tell_instead_hint)) },
        )
        Row(
            Modifier.fillMaxWidth().bringIntoViewRequester(below).watched(still).testTag("say-send"),
            horizontalArrangement = Arrangement.End,
        ) {
            TextAction(stringResource(R.string.cancel), { work.say = null })
            // The words stay until they have arrived.
            TextAction(
                stringResource(R.string.send),
                {
                    if (still.counts()) afterTyping {
                        work.say?.trim()?.ifEmpty { null }?.let { model.answer(open, Answer.Deny(it)) }
                    }
                },
                enabled = text.isNotBlank() && answering?.state != Answering.State.Sending,
            )
        }
        return
    }
    val sending = answering?.state == Answering.State.Sending
    val done = answering?.state == Answering.State.Done
    // A screen reader says what each answer is for: it reads a button without what stands above it.
    // Only what can be said in full is said, so that nobody allows the start of something.
    val said = (inside ?: what.detail).trim()
        .takeIf { it.isNotEmpty() && it.length <= 120 && '\n' !in it }
    // The words alone don't tell an edit from a write over, or what runs outside the sandbox.
    val subject = if (said == null) what.title else "${what.title}: $said"
    val denyName = stringResource(R.string.deny_what, subject)
    val allowName = stringResource(R.string.allow_what, subject)
    fun Modifier.named(name: String) = if (sending || done) this else semantics { contentDescription = name }
    Row(
        Modifier.fillMaxWidth().watched(still),
        horizontalArrangement = Arrangement.spacedBy(Space.xs),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val height = if (compact) 48.dp else 54.dp
        val denied = done && answering?.allows == false
        val allowed = done && answering?.allows == true
        KalaButton(
            stringResource(if (denied) R.string.denied else R.string.deny),
            { if (still.counts()) model.answer(open, Answer.Deny(null)) },
            Modifier.weight(1f).testTag("deny").named(denyName), kind = ButtonKind.Quiet, height = height,
            enabled = !sending && !done, icon = if (denied) Icons.Rounded.Check else null,
        )
        if (!cut) {
            KalaButton(
                stringResource(if (allowed) R.string.allowed else if (sending && answering?.allows == true) R.string.sending else R.string.allow),
                { if (still.counts()) allow(null) },
                Modifier.weight(1f).testTag("allow").named(allowName), height = height,
                enabled = read && !sending && !done, icon = if (allowed) Icons.Rounded.Check else null,
            )
        }
        Box {
            IconAction(
                Icons.Rounded.MoreHoriz, stringResource(R.string.more), { more = true },
                ground = p.fillStrong, size = 48.dp, enabled = !sending && !done,
            )
            DropdownMenu(more, { more = false }) {
                MakesWay { more = false }
                for (choice in if (read && !cut) what.always else emptyList()) {
                    // The detail says for how long and where, which the name alone may not.
                    DropdownMenuItem({
                        Column {
                            Text(choice.name)
                            if (choice.detail.isNotBlank()) Text(choice.detail, style = Type.footnote, color = p.inkThird)
                        }
                    }, { more = false; allow(choice.id) })
                }
                DropdownMenuItem({ Text(stringResource(R.string.tell_instead)) }, { more = false; work.say = "" })
            }
        }
    }
}

/**
 * A file inside [folder] as the notification names it: from that folder's name on, or from "~" where
 * the folder is the home folder. Null for anything else, which stays as it came.
 */
internal fun fromFolder(path: String, folder: String, home: String, windows: Boolean): String? {
    // On Linux and macOS a "\" is part of a name: "shop\config" is beside "shop", not inside it.
    val separators = if (windows) charArrayOf('/', '\\') else charArrayOf('/')
    val top = folder.trimEnd(*separators)
    // More than one line says more than a path, so it stays as it came.
    if ('\n' in path) return null
    if (top.isEmpty() || !path.startsWith(top) || path.getOrNull(top.length)?.let { it in separators } != true) return null
    val rest = path.substring(top.length + 1).ifEmpty { return null }
    val name = if (top == home.trimEnd(*separators)) "~" else top.substring(top.lastIndexOfAny(separators) + 1)
    return name + path[top.length] + rest
}

/** Whether the end of what scrolls has been laid out in view. */
private val ScrollState.reachedEnd get() = value >= maxValue

/**
 * Whether what Allow would allow has been on screen: all of a command, and all of a change. A change
 * keeps Allow before its end only where the computer says how much is [changed] and not that it must
 * be [seeFirst]: an older computer says neither.
 */
internal fun seenEnough(command: Boolean, change: Boolean, seeFirst: Boolean, changed: String) =
    command && (change || !seeFirst && changed.isNotEmpty())

@Composable
private fun Failure(answering: Answering?) {
    if (answering?.state != Answering.State.Failed) return
    Text(
        answering.problem.orEmpty(),
        Modifier.padding(vertical = Space.xxs).semantics { liveRegion = LiveRegionMode.Polite },
        style = Type.footnoteStrong, color = kala.danger,
    )
}

/**
 * One or more questions: choices, a field for something else, and Send. The questions give way to the
 * keyboard, so that Send stays in reach of who writes.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Questions(
    model: AppModel, open: OpenAsk, questions: List<Question>, compact: Boolean, head: @Composable () -> Unit,
) {
    val work = remember(open.id) { model.work(open) }
    work.secrets.addAll(questions.filter { it.secret }.map { it.id })
    val picked = work.picked
    val typed = work.typed
    // What was picked before may stand here already when the card comes up.
    val still = remember(open.id) { Still() }
    val answering = model.answering[open.id]
    val afterTyping = rememberAfterTyping()
    // Where the one question is the headline above, its choices need the air that its words would give.
    val bare = questions.size == 1 && !(compact && !headline(questions.single().text))
    val down = rememberScrollState()
    // Where each question begins.
    val starts = remember { mutableStateMapOf<String, Int>() }
    val fields = remember(questions) { questions.associate { it.id to FocusRequester() } }
    val focus = LocalFocusManager.current
    val typing = WindowInsets.isImeVisible
    var inField by remember { mutableStateOf(false) }
    // On its way or there: it stands as it was sent.
    val sent = answering?.state == Answering.State.Sending || answering?.state == Answering.State.Done
    val scope = rememberCoroutineScope()
    AboveOrBeside {
        Column(
            Modifier.heightIn(max = if (compact) 340.dp else 520.dp)
                .onFocusChanged { inField = it.hasFocus }
                // The line that is being written is the last in view, and has to be clear.
                .fadeBottom(down.canScrollForward && !typing)
                .verticalScroll(down),
        ) {
            head()
            if (bare) Spacer(Modifier.height(Space.s))
            for (q in questions) {
                // A single question is already the headline of the sheet, and of the card if it is short.
                if (questions.size > 1 || compact && !headline(q.text)) {
                    Text(
                        q.text,
                        Modifier.onPlaced { starts[q.id] = it.positionInParent().y.roundToInt() }
                            .padding(top = Space.xs, bottom = Space.xxs).semantics { heading() },
                        style = if (compact) Type.bodyStrong else Type.title,
                    )
                }
                for (choice in q.choices) {
                    val on = choice.id in picked[q.id].orEmpty()
                    val row = if (q.many) {
                        Modifier.toggleable(on, enabled = !sent, role = Role.Checkbox) {
                            picked[q.id] = if (it) picked[q.id].orEmpty() + choice.id else picked[q.id].orEmpty() - choice.id
                        }
                    } else {
                        Modifier.selectable(on, enabled = !sent, role = Role.RadioButton) {
                            picked[q.id] = setOf(choice.id)
                            typed.remove(q.id)
                        }
                    }
                    Row(row.fillMaxWidth().heightIn(min = 56.dp).padding(vertical = Space.xs), verticalAlignment = Alignment.CenterVertically) {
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
                        Modifier.fillMaxWidth().padding(top = Space.s, bottom = Space.xs)
                            .focusRequester(fields.getValue(q.id)).testTag("free-${q.id}"),
                        readOnly = sent,
                        placeholder = { Text(stringResource(if (q.choices.isEmpty()) R.string.type_answer else R.string.something_else)) },
                        visualTransformation = if (q.secret) PasswordVisualTransformation() else VisualTransformation.None,
                        // The keyboard neither shows nor learns a secret.
                        keyboardOptions = if (q.secret) KeyboardOptions(keyboardType = KeyboardType.Password, autoCorrectEnabled = false) else KeyboardOptions.Default,
                    )
                }
            }
        }
        Column {
            Failure(answering)
            val unanswered = questions.firstOrNull { picked[it.id].isNullOrEmpty() && typed[it.id].isNullOrBlank() }
            val complete = unanswered == null
            // One is answered and another, out of sight, isn't.
            val next = unanswered?.takeIf {
                val answered = questions.any { q -> !picked[q.id].isNullOrEmpty() || !typed[q.id].isNullOrBlank() }
                val inSight by remember(it.id) {
                    derivedStateOf {
                        // At the end of them all there is nothing further to go to.
                        val seen = if (down.reachedEnd) down.viewportSize else down.viewportSize * 3 / 4
                        starts[it.id]?.let { at -> at in down.value..<down.value + seen } == true
                    }
                }
                answered && !inSight
            }
            val done = answering?.state == Answering.State.Done
            KalaButton(
                stringResource(
                    when {
                        done -> R.string.sent
                        answering?.state == Answering.State.Sending -> R.string.sending
                        complete -> R.string.send_answer
                        next != null -> R.string.next_question
                        else -> R.string.choose_answer
                    }),
                {
                    val counts = still.counts()
                    if (next != null) {
                        // What is typed from now on is no longer for the question before.
                        afterTyping {
                            if (next.choices.isEmpty()) fields.getValue(next.id).requestFocus() else if (inField) focus.clearFocus()
                            scope.launch { down.animateScrollTo(starts[next.id] ?: down.maxValue) }
                        }
                    } else if (counts) afterTyping {
                        val replies = questions.map { q ->
                            QuestionReply(q.id, q.choices.map { it.id }.filter { it in picked[q.id].orEmpty() }, typed[q.id]?.trim()?.ifEmpty { null })
                        }
                        model.answer(open, Answer.Replies(replies))
                    }
                },
                Modifier.fillMaxWidth().padding(top = Space.xs).watched(still).testTag("send-answer"),
                enabled = (complete || next != null) && !sent,
                height = if (compact) 48.dp else 54.dp,
            )
        }
    }
}

/**
 * What scrolls and what stands still, one above the other. On a phone held sideways they stand side by
 * side: above its keyboard there is no room for a line and Send below it.
 */
@Composable
private fun AboveOrBeside(two: @Composable () -> Unit) {
    val window = LocalWindowInfo.current.containerSize
    val beside = with(LocalDensity.current) { window.height.toDp() < 480.dp && window.width.toDp() >= 480.dp }
    Layout(two) { (scrolls, stands), room ->
        val free = room.copy(minHeight = 0)
        if (beside) {
            val end = stands.measure(room.copy(minWidth = 0, minHeight = 0, maxWidth = room.maxWidth / 3))
            val gap = Space.m.roundToPx()
            val wide = room.maxWidth - end.width - gap
            val start = scrolls.measure(free.copy(minWidth = wide, maxWidth = wide))
            val high = maxOf(start.height, end.height)
            layout(room.maxWidth, high) {
                start.placeRelative(0, 0)
                end.placeRelative(wide + gap, high - end.height)
            }
        } else {
            val end = stands.measure(free)
            val start = scrolls.measure(free.offset(vertical = -end.height))
            layout(room.maxWidth, start.height + end.height) {
                start.placeRelative(0, 0)
                end.placeRelative(0, start.height)
            }
        }
    }
}

/** Where it comes from: "In ~/work/shop on Studio Mac". */
@Composable
fun askPlace(open: OpenAsk): String =
    stringResource(R.string.in_folder_on, Words.folder(open.ask.folder, open.machine.home), open.machine.name)
