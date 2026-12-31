// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The things of a conversation: what was said, what an agent did, commands and their output, files,
// web apps.

package to.kala.reach.ui.session

import androidx.compose.animation.animateContentSize
import to.kala.reach.design.sign
import to.kala.reach.design.startBar
import to.kala.reach.ui.asks.wanted
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.RadioButtonUnchecked
import androidx.compose.material.icons.outlined.RemoveCircleOutline
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.Language
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material.icons.rounded.IndeterminateCheckBox
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.KalaSheet
import to.kala.reach.design.Radius
import to.kala.reach.design.Signal
import to.kala.reach.design.SignalMark
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.TouchTarget
import to.kala.reach.design.Type
import to.kala.reach.design.fadeEnd
import to.kala.reach.design.kala
import to.kala.reach.model.Answering
import to.kala.reach.model.AppModel
import to.kala.reach.model.ConversationStore
import to.kala.reach.model.Go
import to.kala.reach.model.SessionRef
import to.kala.reach.model.Words
import to.kala.reach.model.isAgent
import to.kala.reach.model.troubleWords
import to.kala.reach.ui.Confirm
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import uniffi.kr_core.Sending
import uniffi.kr_core.Trouble
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.FileRef
import uniffi.kr_wire.Item
import uniffi.kr_wire.RunState
import uniffi.kr_wire.TodoState
import uniffi.kr_wire.What
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import to.kala.reach.design.Beside
import to.kala.reach.design.widthOf
import androidx.compose.ui.unit.Dp

/** Lines of output shown before "show all". */
private const val SHORT = 12

/** Letters of a report that stand in the conversation: more than most have, and drawn in one go. */
private const val DRAWN_AT_ONCE = 16_000

/** How the question about a run stands, said on the run's own row. */
sealed interface RunAsk {
    data object Waiting : RunAsk

    /** With what the person said to do instead, if they did. */
    data class Denied(val said: String?) : RunAsk
}

/**
 * The rows of a conversation, and what was asked about the runs among them. Allowing a run and the
 * run itself are one action, so they are one row; what a card below shows ([carded], by the ask's
 * own id) isn't said here as well, its lines come once the card has gone; and while an [agent] is in
 * front, the command that started it isn't shown, since its name is at the top.
 */
fun oneRowEach(items: List<Item>, carded: Set<String>, agent: Boolean): Pair<List<Item>, Map<String, RunAsk>> {
    // The question, and the run that it asks about.
    val theCards = HashSet<String>()
    for (item in items) {
        if ((item.what as? What.Asked)?.ask !in carded) continue
        theCards.add(item.id)
        theCards.add(item.id.removeSuffix("/ask"))
    }
    val runs = items.filter { it.what is What.Ran || it.what is What.Edited }.mapTo(HashSet()) { it.id }
    val asks = HashMap<String, RunAsk>()
    val rows = items.filter { item ->
        if (item.id in theCards) return@filter false
        // Only the computer's shell leaves a run open: an agent's own steps run or end.
        if (agent && (item.what as? What.Ran)?.state == RunState.OPEN) return@filter false
        val asked = item.what as? What.Asked ?: return@filter true
        val run = item.id.removeSuffix("/ask")
        if (run != item.id && run in runs) {
            if (asked.reply == null) {
                asks[run] = RunAsk.Waiting
            } else if (asked.reply?.startsWith("Denied") == true) {
                asks[run] = RunAsk.Denied(asked.reply?.substringAfter("Denied: ", "")?.ifBlank { null })
            }
            false
        } else {
            true
        }
    }
    return rows to asks
}

/** A row of the conversation: what the computer has of it, or a message that is still this phone's own. */
sealed interface Entry {
    val key: String

    data class Of(val item: Item) : Entry {
        override val key get() = item.id
    }

    data class Own(val sending: Sending) : Entry {
        override val key get() = "sending-${sending.id}"
    }
}

/** The conversation with each message that failed where it did, and what is on its way at the end. */
fun withSending(items: List<Item>, sending: List<Sending>): List<Entry> = buildList {
    val own = ArrayDeque(sending)
    for (item in items) {
        while (own.firstOrNull()?.after?.let { it < item.place } == true) add(Entry.Own(own.removeFirst()))
        add(Entry.Of(item))
    }
    own.mapTo(this) { Entry.Own(it) }
}

@Composable
fun ItemView(
    model: AppModel,
    store: ConversationStore,
    item: Item,
    shell: Boolean,
    home: String,
    /** The folder the last command before this one ran in. */
    before: String?,
    asked: RunAsk? = null,
) {
    val p = kala
    // A path is written from where it was said: a shell may be in another folder by now. An agent
    // names a folder only where it isn't its own, so there the one before says nothing.
    val from = item.from ?: (item.what as? What.Ran)?.folder ?: before.takeUnless { store.session?.isAgent == true }
    val open: (String) -> Unit = { url -> openLink(model, store.ref, url, from) }
    Box(Modifier.fillMaxWidth().padding(horizontal = Space.page)) {
        when (val what = item.what) {
            // A shell's line that waits is kept by the computer too, so it can be taken back.
            is What.Said -> if (what.held || what.queued && shell) {
                Held(model, store, item.id, what.text, what.files, waits = !what.held)
            } else {
                Said(model, store.ref, what.text, what.files, if (what.queued) waitsFor(model, store.ref) else null)
            }
            is What.Wrote -> Column {
                Markdown(if (what.writing) what.text + " ▍" else what.text, onLink = open)
            }
            is What.Thought -> Folded(stringResource(R.string.thought)) {
                Text(what.text, style = Type.secondary, color = p.inkSecond)
            }
            is What.Ran -> {
                val folder = what.folder
                // The steps of an agent that has ended stand in the shell's conversation as they were.
                val command = shell && what.icon.isEmpty() && what.detail.isEmpty() && !what.words
                Column {
                    if (command && folder != null && before != null && folder != before) FolderDivider(Words.folder(folder, home))
                    if (command) Command(model, store, item, what, asked)
                    else Tool(store, item, what, folder?.let { Words.folder(it, home) }, asked, open)
                    Instead(asked)
                }
            }
            is What.Edited -> Column {
                Edited(model, store.ref, what, asked)
                Instead(asked)
            }
            is What.File -> FileCard(model, store.ref, what.file)
            is What.Link -> Card(
                icon = Icons.Outlined.Language,
                title = what.title.ifBlank { stringResource(R.string.web_app) },
                note = "localhost:${what.port}" + if (what.up) "" else " · " + stringResource(R.string.stopped),
                action = stringResource(R.string.open),
                enabled = what.up,
            ) {
                // The card is about its port. The address may name one page of it.
                val page = android.net.Uri.parse(what.url).takeIf { it.host != null }?.inside().orEmpty()
                model.go(Go.Web(store.ref.machine, what.port.toInt(), page))
            }
            is What.Plan -> Column(
                Modifier.fillMaxWidth().clip(RoundedCornerShape(Radius.card)).background(p.fill).padding(Space.m),
            ) {
                Text(stringResource(R.string.plan), style = Type.footnoteStrong, color = p.inkThird)
                Markdown(what.text, onLink = open)
            }
            is What.Todo -> Column(verticalArrangement = Arrangement.spacedBy(Space.xxs)) {
                for (entry in what.entries) {
                    Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.semantics(mergeDescendants = true) {}) {
                        val (icon, word) = when (entry.state) {
                            TodoState.DONE -> Icons.Rounded.CheckBox to R.string.done
                            TodoState.DOING -> Icons.Rounded.IndeterminateCheckBox to R.string.doing
                            else -> Icons.Rounded.CheckBoxOutlineBlank to R.string.to_do
                        }
                        Icon(icon, stringResource(word), Modifier.size(18.dp), tint = if (entry.state == TodoState.DONE) p.ok else p.inkThird)
                        Text(
                            entry.text, Modifier.padding(start = Space.xs), style = Type.secondary,
                            color = if (entry.state == TodoState.DONE) p.inkThird else p.ink,
                        )
                    }
                }
            }
            // What was asked, and under it what was answered. A question has no detail and stands as it
            // is, and so does a plan, which was written above; any other permission has what it was for.
            is What.Asked -> Column {
                Text(
                    if (what.detail.isBlank()) what.title
                    else "${wanted(what.title, R.string.asked_to)} · ${what.detail}",
                    style = Type.footnote, color = p.inkThird, maxLines = 2, overflow = TextOverflow.Ellipsis,
                )
                Text(
                    what.reply ?: stringResource(R.string.waiting),
                    style = Type.footnoteStrong, color = p.inkSecond, maxLines = 2, overflow = TextOverflow.Ellipsis,
                )
            }
            is What.Note -> Text(
                what.text, Modifier.fillMaxWidth(), style = Type.footnote,
                color = if (what.bad) p.danger else p.inkThird, textAlign = TextAlign.Center,
            )
            What.Unknown -> {}
        }
    }
}

/** A link of a reply or of a program's screen: a web page, or a file of the computer as its card opens it. */
fun openLink(model: AppModel, ref: SessionRef, link: String, from: String? = null) {
    when (val target = linkTarget(link, from ?: model.session(ref)?.folder)) {
        is LinkTarget.Web -> openPage(model, ref, target.url)
        is LinkTarget.OnComputer -> {
            val extension = target.name.substringAfterLast('.', "").lowercase()
            val mime = android.webkit.MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension).orEmpty()
            model.go(Go.File(ref.machine, target.path, target.name, mime))
        }
        LinkTarget.Nowhere -> {}
    }
}

/** What an address says after the computer and the port. */
private fun android.net.Uri.inside() =
    encodedPath.orEmpty() + (encodedQuery?.let { "?$it" } ?: "") + (encodedFragment?.let { "#$it" } ?: "")

private fun openPage(model: AppModel, ref: SessionRef, url: String) {
    val uri = android.net.Uri.parse(url)
    val local = uri.host in setOf("localhost", "127.0.0.1", "0.0.0.0", "::1", "[::1]", "::", "[::]")
    if (local) {
        model.go(Go.Web(ref.machine, if (uri.port > 0) uri.port else if (uri.scheme == "https") 443 else 80, uri.inside()))
    } else {
        model.openWeb(url)
    }
}

/** My own words, on the right. */
@Composable
private fun Said(model: AppModel, ref: SessionRef, text: String, files: List<FileRef>, note: String?) {
    val p = kala
    // My words open a turn.
    Column(Modifier.fillMaxWidth().padding(top = Space.s), horizontalAlignment = Alignment.End) {
        if (text.isNotBlank()) {
            val room = gutter()
            SelectionContainer { Bubble(text, Modifier.padding(start = room)) }
        }
        for (file in files) {
            TextAction(file.name, { model.go(Go.File(ref.machine, file.path, file.name, file.mime)) }, icon = Icons.Outlined.Description)
        }
        if (note != null) Text(note, style = Type.caption, color = p.inkThird)
    }
}

/** What a message to an agent waits for: the person, while the agent asks them something on its card. */
@Composable
private fun waitsFor(model: AppModel, ref: SessionRef): String {
    // One with an answer on its way waits for nobody.
    val asks = model.openAsks.filter {
        it.ref == ref && model.answering[it.id].let { answer -> answer == null || answer.state == Answering.State.Failed }
    }
    val asked = asks.firstOrNull { it.id == model.wantAsk?.id } ?: asks.firstOrNull()
    return stringResource(
        when (asked?.ask?.what) {
            is AskWhat.Question -> R.string.waits_for_answer
            is AskWhat.Permission -> R.string.waits_for_allow
            else -> R.string.queued
        },
    )
}

/**
 * A message that the computer keeps: one that waited when the agent was stopped, which goes only if the
 * person says so, or a line that [waits] for the shell's command to end.
 */
@Composable
private fun Held(
    model: AppModel,
    store: ConversationStore,
    item: String,
    text: String,
    files: List<FileRef>,
    waits: Boolean,
) {
    val ready = store.session?.front != null && item !in store.pressing
    fun press(command: String) = store.press(command, item) { model.problem = model.words(it) }
    val send = stringResource(R.string.send_this_message)
    val delete = stringResource(R.string.delete_this_message)
    var deleting by remember(item) { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().testTag("held-$item"), horizontalAlignment = Alignment.End) {
        Said(model, store.ref, text, files, stringResource(if (waits) R.string.waits_for_command else R.string.not_sent))
        // By the program in front: a button that is being touched is for that one.
        key(store.session?.front) {
            Row {
                TextAction(
                    stringResource(R.string.delete), { deleting = true },
                    Modifier.semantics { contentDescription = delete }, color = kala.inkSecond, enabled = ready,
                )
                if (!waits) {
                    TextAction(
                        stringResource(R.string.send), { press("held/send") },
                        Modifier.semantics { contentDescription = send }, enabled = ready,
                    )
                }
            }
        }
    }
    // The words go with it, so it asks first.
    if (deleting) {
        Confirm(
            stringResource(R.string.delete_message_title),
            stringResource(if (waits) R.string.delete_waiting_body else R.string.delete_message_body),
            stringResource(R.string.delete_message),
            onDismiss = { deleting = false },
        ) { press("held/delete") }
    }
}

/** The room left of my own messages, where "Sending" stands: more where text is large. */
@Composable
private fun gutter() = with(LocalDensity.current) { maxOf(56.dp, (Type.caption.fontSize * 4.7f).toDp()) }

@Composable
private fun Bubble(text: String, modifier: Modifier, color: Color = kala.ink) {
    Text(
        text,
        modifier
            .widthIn(max = 320.dp)
            .clip(RoundedCornerShape(20.dp, 20.dp, 6.dp, 20.dp))
            .background(kala.fill)
            .padding(horizontal = 14.dp, vertical = 10.dp),
        style = Type.body, color = color,
    )
}

/** A message on its way, or one that didn't get through. */
@Composable
fun SendingView(store: ConversationStore, sending: Sending) {
    val p = kala
    // Spaced as the message is once it has arrived, so that it doesn't move then.
    Column(Modifier.fillMaxWidth().padding(start = Space.page, end = Space.page, top = Space.s), horizontalAlignment = Alignment.End) {
        val failed = sending.failed
        // "Sending" stands beside the message, so that nothing moves when it arrives: a line under
        // it would drop the conversation just before the answer lifts it again.
        Row(verticalAlignment = Alignment.Bottom) {
            Box(Modifier.width(gutter()), contentAlignment = Alignment.BottomEnd) {
                if (failed == null && !sending.waiting) {
                    Text(
                        stringResource(R.string.sending),
                        Modifier.wrapContentWidth(Alignment.End, unbounded = true).padding(end = Space.xs, bottom = 2.dp),
                        style = Type.caption, color = p.inkThird, maxLines = 1, softWrap = false,
                    )
                }
            }
            Bubble(
                sending.text.ifBlank { sending.files.joinToString { it.name } },
                Modifier.weight(1f, fill = false),
                if (failed == null) p.inkSecond else p.ink,
            )
        }
        if (failed == null && sending.waiting) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.waiting_to_send), style = Type.caption, color = p.inkThird)
                TextAction(stringResource(R.string.delete), { store.cancel(sending.id) }, color = p.inkSecond)
            }
        } else if (failed != null) {
            Text(failed.text, style = Type.footnote, color = p.danger, textAlign = TextAlign.End)
            val front = store.session?.front
            key(front) {
                Row {
                    TextAction(stringResource(R.string.delete), { store.cancel(sending.id) }, color = p.inkSecond)
                    if (sending.again) {
                        TextAction(stringResource(R.string.send_again), { front?.let { store.retry(sending.id, it) } })
                    } else if (sending.text.isNotBlank()) {
                        CopyAction(sending.text)
                    }
                }
            }
        }
    }
}

/** A heading that opens what is under it. */
@Composable
private fun Folded(title: String, content: @Composable () -> Unit) {
    var open by rememberSaveable { mutableStateOf(false) }
    val unfolds = LocalUnfolds.current
    Column(Modifier.animateContentSize()) {
        Row(
            Modifier.clickable { unfolds(false); open = !open }.heightIn(min = TouchTarget).fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(title, style = Type.secondary, color = kala.inkThird)
            Icon(
                if (open) Icons.Rounded.KeyboardArrowDown else Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                null, Modifier.size(18.dp), tint = kala.inkThird,
            )
        }
        if (open) content()
    }
}

/** What a step was done with, as much of it as one line holds. */
@Composable
private fun Detail(detail: String, modifier: Modifier, color: Color, laid: (TextLayoutResult) -> Unit) = Text(
    detail, modifier, style = Type.monoSmall, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis, onTextLayout = laid,
)

/** One thing an agent did, in one row. It opens where there is more of it, also if only its words are cut. */
@Composable
private fun ToolRow(
    icon: ImageVector,
    title: String,
    detail: String?,
    trailing: @Composable () -> Unit,
    content: (@Composable () -> Unit)?,
    /** The detail stands under the title, as a command under what it is for. */
    under: Boolean = false,
    /** It is being done now: the mark that turns stands where the sign was. */
    running: Boolean = false,
) {
    val p = kala
    var open by rememberSaveable { mutableStateOf(false) }
    var cut by remember(title, detail) { mutableStateOf(false) }
    val unfolds = LocalUnfolds.current
    val opens = content != null || cut || open
    fun laid(words: TextLayoutResult) { if (words.hasVisualOverflow) cut = true }
    Column(Modifier.animateContentSize()) {
        Row(
            Modifier
                .fillMaxWidth()
                .then(if (opens) Modifier.clickable(role = Role.Button) { unfolds(false); open = !open } else Modifier)
                // Lower than a finger: what is tapped reaches past the row, and the rows of one turn
                // stand as close as its text does.
                .heightIn(min = 32.dp),
            // Beside many lines the sign and what says how it went stand at the first.
            verticalAlignment = if (open && cut) Alignment.Top else Alignment.CenterVertically,
        ) {
            Box(Modifier.padding(vertical = 2.dp).size(18.dp), contentAlignment = Alignment.Center) {
                if (running) SignalMark(Signal.Working, stringResource(R.string.running_now))
                else Icon(icon, null, Modifier.size(18.dp), tint = p.inkThird)
            }
            Spacer(Modifier.width(Space.s))
            // What says how it went stands beside, or below where the words need the whole line.
            val end = @Composable {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    trailing()
                    if (opens) {
                        Icon(
                            if (open) Icons.Rounded.KeyboardArrowDown else Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                            null, Modifier.size(18.dp), tint = p.inkThird,
                        )
                    }
                }
            }
            val alone = detail.isNullOrBlank()
            Beside(
                Modifier.weight(1f),
                // The words break into two lines before the time goes below them: so it stands at the same
                // place in every row. Open they may be many, and then they have the whole width.
                firstNeeds = widthOf(title.take(16), Type.secondaryStrong).takeIf { (alone || under) && !(open && cut) },
                first = {
                    val name = @Composable { most: Modifier ->
                        Text(
                            title, most, style = Type.secondaryStrong, maxLines = if (open) Int.MAX_VALUE else 2,
                            overflow = TextOverflow.Ellipsis, onTextLayout = ::laid,
                        )
                    }
                    if (alone || under) Column(Modifier.padding(vertical = 2.dp)) {
                        name(Modifier)
                        if (!alone && !open) Detail(detail, Modifier, p.inkThird, ::laid)
                    } else Row(verticalAlignment = Alignment.CenterVertically) {
                        name(Modifier.widthIn(max = 200.dp))
                        Detail(detail, Modifier.padding(start = 6.dp).weight(1f, fill = false), p.inkSecond, ::laid)
                    }
                },
                second = end,
            )
        }
        if (open && under && !detail.isNullOrBlank()) {
            Text(
                detail, Modifier.padding(start = 18.dp + Space.s, bottom = Space.xxs), style = Type.monoSmall, color = p.inkSecond,
            )
        }
        if (open) content?.invoke()
    }
}

/** What was said when a run was denied. */
@Composable
private fun Instead(asked: RunAsk?) {
    val said = (asked as? RunAsk.Denied)?.said ?: return
    Text("“$said”", style = Type.footnote, color = kala.inkSecond, modifier = Modifier.padding(bottom = Space.xxs))
}

@Composable
private fun AskMark(asked: RunAsk) {
    Text(
        stringResource(if (asked == RunAsk.Waiting) R.string.waiting else R.string.denied),
        style = Type.footnoteStrong, color = if (asked == RunAsk.Waiting) kala.amberText else kala.danger,
    )
}

@Composable
private fun RunMark(state: RunState, exit: Int?, took: ULong?) {
    val p = kala
    val res = LocalContext.current.resources
    when (state) {
        RunState.RUNNING -> SignalMark(Signal.Working, stringResource(R.string.running_now))
        RunState.FAILED -> Text(
            if (took != null) stringResource(R.string.failed_after, Words.took(res, took))
            else stringResource(R.string.failed),
            style = Type.footnoteStrong, color = p.danger,
        )
        RunState.STOPPED -> Text(stringResource(R.string.stopped), style = Type.footnote, color = p.inkThird)
        // It waits for the person, so nothing spins.
        RunState.OPEN -> Text(stringResource(R.string.open), style = Type.footnote, color = p.inkThird)
        RunState.GOOD, RunState.UNKNOWN -> Text(took?.let { Words.took(res, it) }.orEmpty(), style = Type.footnote, color = p.inkThird)
    }
}

@Composable
private fun Tool(
    store: ConversationStore, item: Item, ran: What.Ran, folder: String?, asked: RunAsk?, onLink: (String) -> Unit,
) {
    val prints = ran.output.isNotBlank() || ran.more
    val running = ran.state == RunState.RUNNING && asked == null
    // A tick beside "Denied" or "Failed" would say both, and a step whose end nobody knows gets none.
    val plain = when {
        asked == RunAsk.Waiting || asked == null && ran.state == RunState.UNKNOWN -> Icons.Outlined.RadioButtonUnchecked
        asked != null || ran.state == RunState.STOPPED -> Icons.Outlined.RemoveCircleOutline
        ran.state == RunState.FAILED -> Icons.Outlined.ErrorOutline
        else -> Icons.Outlined.CheckCircle
    }
    ToolRow(
        // "Ran npm test" has said "npm test": the title gets the room.
        sign(ran.icon) ?: plain, ran.title, ran.detail.takeIf { !" ${ran.title} ".contains(" $it ") },
        running = running,
        trailing = { if (asked != null) AskMark(asked) else if (!running) RunMark(ran.state, ran.exit, ran.took) },
        content = if (!prints && folder == null) null else {
            {
                Column {
                    // Only a command that ran elsewhere than the agent says where.
                    folder?.let { Text(stringResource(R.string.in_folder, it), style = Type.footnote, color = kala.inkThird) }
                    if (prints && ran.words) SaidByAgent(store, item, ran, onLink)
                    else if (prints) Output(store, item.id, item.rev, ran.output, ran.more)
                }
            }
        },
        under = true,
    )
}

/** A command and what it printed. */
@Composable
private fun Command(model: AppModel, store: ConversationStore, item: Item, ran: What.Ran, asked: RunAsk?) {
    val p = kala
    val context = LocalContext.current
    val failed = ran.state == RunState.FAILED
    Row(Modifier.fillMaxWidth().then(if (failed) Modifier.startBar(p.danger).padding(start = 3.dp) else Modifier)) {
        Column(Modifier.weight(1f).padding(start = if (failed) Space.xs else 0.dp)) {
            val bold = Type.mono.copy(fontWeight = androidx.compose.ui.text.font.FontWeight.Bold)
            Beside(
                // A short command stays on its line, and a long one gets more than a few letters of it.
                firstNeeds = widthOf(ran.title.take(12), bold),
                first = { SelectionContainer { Text(ran.title, style = bold) } },
                second = {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        if (ran.state == RunState.GOOD) {
                            Icon(Icons.Rounded.Check, stringResource(R.string.done), Modifier.size(14.dp), tint = p.ok)
                            Spacer(Modifier.width(4.dp))
                        }
                        if (asked != null) AskMark(asked) else RunMark(ran.state, ran.exit, ran.took)
                        Spacer(Modifier.width(Space.xs))
                        Text(Words.clock(context, item.at), style = Type.caption, color = p.inkThird)
                    }
                },
            )
            if (ran.output.isNotBlank() || ran.more) Output(store, item.id, item.rev, ran.output, ran.more)
        }
    }
}

/** What one agent said to another: as an answer, a shade back. A long one goes on where its start ends. */
@Composable
private fun SaidByAgent(store: ConversationStore, row: Item, ran: What.Ran, onLink: (String) -> Unit) {
    val (item, rev) = row.id to row.rev
    // The same row can say something else later: first what an agent was told, then its report.
    val all = store.said[item]?.takeIf { ran.more && it.first == rev }?.second
    val first = remember(all) { all?.takeIf { it.length > DRAWN_AT_ONCE }?.take(DRAWN_AT_ONCE)?.substringBeforeLast('\n') }
    var whole by rememberSaveable(item) { mutableStateOf(false) }
    // Still so for a row that was out of view meanwhile.
    var asks by rememberSaveable(item, rev.toLong()) { mutableStateOf(false) }
    var failed by remember(item, rev) { mutableStateOf<String?>(null) }
    val didntWork = stringResource(R.string.didnt_work)
    val unfolds = LocalUnfolds.current
    LaunchedEffect(item, rev, asks) {
        if (!asks) return@LaunchedEffect
        failed = null
        try {
            val words = store.output(item)
            // The page may have been moved since the tap.
            unfolds(true)
            if (!words.isNullOrEmpty()) store.said[item] = rev to words
        } catch (e: Trouble) {
            unfolds(true)
            failed = troubleWords(e) ?: didntWork
        }
        asks = false
    }
    Column(Modifier.animateContentSize()) {
        Markdown(
            first ?: all ?: ran.output,
            Modifier
                .padding(vertical = Space.xxs)
                .clip(RoundedCornerShape(Radius.small))
                .background(kala.fill)
                .padding(Space.s),
            quiet = true, onLink = onLink,
        )
        if (first != null) TextAction(stringResource(R.string.show_all), { whole = true })
        if (ran.more && all == null) {
            // As high while it waits, so that nothing moves.
            TextAction(
                stringResource(if (asks) R.string.getting_the_rest else R.string.show_all), { unfolds(true); asks = true },
                color = if (asks) kala.inkThird else kala.sageText, enabled = !asks,
            )
        }
        failed?.let { Text(it, style = Type.footnote, color = kala.danger) }
    }
    if (whole) store.said[item]?.let { (_, words) -> WordsSheet(ran.title, words, onLink) { whole = false } }
}

/** All of a long report, on a page of its own. */
@Composable
private fun WordsSheet(title: String, words: String, onLink: (String) -> Unit, onDismiss: () -> Unit) = KalaSheet(
    onDismiss, Modifier.statusBarsPadding(), rememberModalBottomSheetState(skipPartiallyExpanded = true),
) {
    Text(title, Modifier.padding(horizontal = Space.page).semantics { heading() }, style = Type.sheetTitle)
    LongMarkdown(
        words, Modifier.weight(1f).padding(horizontal = Space.page).padding(top = Space.m).navigationBarsPadding().testTag("words"),
    ) {
        onDismiss()
        onLink(it)
    }
}

/** Long output folds to "48 lines, show all". */
@Composable
private fun Output(store: ConversationStore, item: String, rev: ULong, output: String, more: Boolean) {
    val p = kala
    var all by rememberSaveable(item) { mutableStateOf(false) }
    // All of it, and which state of the item it is: a command that goes on prints more.
    var full by remember(item) { mutableStateOf<Pair<ULong, String>?>(null) }
    var failed by remember(item) { mutableStateOf<String?>(null) }
    var attempt by remember(item) { mutableIntStateOf(0) }
    val didntWork = stringResource(R.string.didnt_work)
    val unfolds = LocalUnfolds.current
    val latest by rememberUpdatedState(rev)
    // A command that goes on changes the item many times a second. A fetch on its way is never given
    // up, or over a slow connection none would arrive: the next one starts a little after it, and the
    // last state is fetched too.
    LaunchedEffect(item, more, all, attempt) {
        if (!all || !more) return@LaunchedEffect
        snapshotFlow { latest }.conflate().collect { now ->
            if (full?.first == now) return@collect
            failed = null
            try {
                full = store.output(item)?.let { now to it }
            } catch (e: Trouble) {
                failed = troubleWords(e) ?: didntWork
            }
            delay(3_000)
        }
    }
    val text = full?.second.takeIf { more } ?: output
    val lines = text.trimEnd('\n').split('\n')
    // The button is as high as two lines and more: it stands for no fewer.
    val folded = !all && lines.size > SHORT + if (more) 0 else 2
    val shown = if (folded) lines.takeLast(SHORT).joinToString("\n") else lines.joinToString("\n")
    Column(Modifier.animateContentSize()) {
        val styled = remember(shown, p.dark) { ansi(shown, p.dark, p.inkSecond, p.ground) }
        val across = rememberScrollState()
        SelectionContainer {
            Text(
                styled,
                Modifier.fillMaxWidth().fadeEnd(across).horizontalScroll(across).padding(vertical = Space.xxs),
                style = Type.monoSmall, color = p.inkSecond, softWrap = false,
            )
        }
        if (folded || more && (full == null || failed != null)) {
            TextAction(
                // Only the end is here when there is more, and its count would be wrong.
                if (folded && !more) pluralStringResource(R.plurals.lines_show_all, lines.size, lines.size)
                else stringResource(R.string.show_all),
                { unfolds(false); all = true; attempt++ },
            )
        }
        failed?.let { Text(it, style = Type.footnote, color = p.danger) }
    }
}

@Composable
private fun FolderDivider(folder: String) {
    val p = kala
    Row(Modifier.fillMaxWidth().padding(vertical = Space.xs), verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.width(16.dp).height(1.dp).background(p.line))
        Text(folder, Modifier.padding(horizontal = Space.xs), style = Type.monoSmall, color = p.inkThird, maxLines = 1)
        Box(Modifier.weight(1f).height(1.dp).background(p.line))
    }
}

@Composable
private fun Edited(model: AppModel, ref: SessionRef, edited: What.Edited, asked: RunAsk?) {
    val p = kala
    ToolRow(
        Icons.Outlined.Edit,
        stringResource(if (edited.created) R.string.created else R.string.edited),
        edited.file.name,
        trailing = {
            if (asked != null) {
                AskMark(asked)
            } else {
                Text("+${edited.added} −${edited.removed}", style = Type.footnote, color = p.inkSecond)
            }
        },
        content = {
            Column {
                TextAction(stringResource(R.string.open_file), {
                    model.go(Go.File(ref.machine, edited.file.path, edited.file.name, edited.file.mime))
                })
                if (edited.diff.isNotBlank()) DiffView(edited.diff, edited.file.path, Modifier.fillMaxWidth().heightIn(max = 360.dp))
            }
        },
    )
}

@Composable
private fun FileCard(model: AppModel, ref: SessionRef, file: FileRef) {
    val context = LocalContext.current
    val image = file.mime.startsWith("image/")
    Card(
        icon = if (image) Icons.Outlined.Image else Icons.Outlined.Description,
        title = file.name,
        note = stringResource(if (image) R.string.image_size else R.string.file_size, Words.size(context, file.size)),
        action = stringResource(R.string.open),
        enabled = true,
    ) { model.go(Go.File(ref.machine, file.path, file.name, file.mime)) }
}

@Composable
private fun Card(icon: ImageVector, title: String, note: String, action: String, enabled: Boolean, onClick: () -> Unit) {
    val p = kala
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(Radius.card))
            .background(p.fill)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .padding(Space.s)
            .heightIn(min = TouchTarget),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            Modifier.size(44.dp).clip(RoundedCornerShape(Radius.small)).background(p.surface).border(1.dp, p.lineSoft, RoundedCornerShape(Radius.small)),
            contentAlignment = Alignment.Center,
        ) { Icon(icon, null, tint = p.inkSecond) }
        Column(Modifier.weight(1f).padding(horizontal = Space.s)) {
            Text(title, style = Type.secondaryStrong, maxLines = 2, overflow = TextOverflow.MiddleEllipsis)
            Text(note, style = Type.footnote, color = p.inkThird)
        }
        Text(action, style = Type.secondaryStrong, color = if (enabled) p.sageText else p.inkThird)
    }
}
