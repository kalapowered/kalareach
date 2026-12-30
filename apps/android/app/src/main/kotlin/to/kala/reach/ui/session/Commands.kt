// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The palette of one session: the whole list, and what running a command needs first (a choice, or a
// line of text).

package to.kala.reach.ui.session

import androidx.compose.material.icons.outlined.PushPin
import to.kala.reach.design.KalaSheet
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.PushPin
import androidx.compose.material.icons.rounded.RadioButtonChecked
import androidx.compose.material.icons.rounded.RadioButtonUnchecked
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.SectionLabel
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.sign
import to.kala.reach.model.AppModel
import to.kala.reach.model.SessionRef
import to.kala.reach.ui.rememberAfterTyping
import uniffi.kr_core.Trouble
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import uniffi.kr_core.MachineLink
import uniffi.kr_core.PaletteEntry
import uniffi.kr_wire.Does
import uniffi.kr_wire.PaletteCommand
import uniffi.kr_wire.SessionKind
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.LaunchedEffect

/** Two skills may share a name; the computer runs the first, and the lists can hold each only once. */
private fun once(entries: List<PaletteEntry>) = entries.distinctBy { it.command.id }

@Stable
class Commands(private val model: AppModel, val ref: SessionRef) {
    // What was used since the last time takes its new place now, and not while this is shown.
    var entries by mutableStateOf(once(model.core.openPalette(ref.machine, ref.session)))
        private set

    /** The command waiting for its line of text, or for one of its choices. */
    var filling by mutableStateOf<PaletteCommand?>(null)
    var picking by mutableStateOf<PaletteCommand?>(null)

    /** The program that was in front when that was asked: the answer is for it and no other. */
    private var askedOf: ULong? = null

    /** The line that didn't go, and its command, for the field that asks for it again. */
    private var refused: Pair<String, String>? = null

    fun typed(command: PaletteCommand) = refused?.takeIf { it.first == command.id }?.second.orEmpty()

    /** The command on its way to the machine. No other can be tapped until it has been taken. */
    var sending by mutableStateOf<String?>(null)
        private set

    /** Counts what the person pressed, keys too, after which a screen follows its cursor again. */
    var pressed by mutableIntStateOf(0)
        private set

    fun reload() {
        entries = once(model.core.palette(ref.machine, ref.session))
    }

    val shown get() = entries.filter { !it.hidden }

    /** The program in front. */
    val front get() = model.session(ref)?.front

    /** Whether what is tapped would reach the computer now: without that the buttons are grey. */
    val live get() = model.card(ref.machine)?.link == MachineLink.Connected

    /** Whether a command can be tapped: none waits to be taken, and the computer is there. */
    val free get() = sending == null && live

    /** Commands that start a program, shown as big buttons in an empty shell. */
    val starts get() = shown.map { it.command }.filter { it.starting }

    /** Whether a shell alias runs a coding agent: the machine says so beside what it can start. */
    fun startsAgent(command: String) = model.card(ref.machine)?.apps?.any { it.id == command && it.agent } == true

    fun run(command: PaletteCommand, value: String? = null) {
        if (sending != null) return
        val shown = model.session(ref)?.front ?: model.conversation(ref).session?.front
        if (value == null && (command.does is Does.Fill || command.does is Does.Pick)) {
            askedOf = shown
            if (command.does is Does.Fill) filling = command else picking = command
            return
        }
        val front = (if (value == null) shown else askedOf ?: shown) ?: return
        pressed++
        // A key is one step through a menu and the next one follows at once, so nothing is greyed.
        if (command.isKey) {
            model.scope.launch {
                try {
                    model.saysIfSlow(ref) { model.core.run(ref.machine, ref.session, front, command.id, null) }
                } catch (e: Trouble) {
                    model.problem = model.words(e)
                }
            }
            return
        }
        sending = command.id
        model.scope.launch {
            // Grey for a second at least, so that a quick answer can't be tapped twice. A failure
            // gives the buttons back at once.
            val least = launch { delay(1_000) }
            try {
                model.saysIfSlow(ref) { model.core.run(ref.machine, ref.session, front, command.id, value) }
                if (refused?.first == command.id) refused = null
                reload()
                least.join()
            } catch (e: Trouble) {
                least.cancel()
                model.problem = model.words(e)
                // What was typed for it is there again, still for the program it was typed for.
                if (value != null && command.does is Does.Fill) {
                    refused = command.id to value
                    if (filling == null) filling = command
                }
            }
            sending = null
        }
    }

    /** Stop was just tapped: a second tap would send the key again. */
    var stopping by mutableStateOf(false)
        private set

    /** The Stop of what runs. None where the computer offers none. */
    val stop: String? get() = entries.firstOrNull { it.command.stops }?.command?.id
        // A shell takes it all the time, and leaves it out of its list for the sake of this button.
        ?: "shell/stop".takeIf { model.session(ref)?.kind == SessionKind.SHELL }

    fun stop() {
        val session = model.session(ref) ?: return
        val stop = stop ?: return
        if (stopping) return
        stopping = true
        model.scope.launch {
            delay(1_000)
            stopping = false
        }
        model.interrupt(ref)
        pressed++
        model.scope.launch {
            try {
                model.saysIfSlow(ref) { model.core.run(ref.machine, ref.session, session.front, stop, null) }
            } catch (e: Trouble) {
                model.problem = model.words(e)
            }
        }
    }

    /** Which of the two rows each command stands in, for as long as one of them is still there. */
    private val rows = HashMap<String, Int>()

    /** The first above, the second under it, and so on. What comes later makes no other change its row. */
    fun rowOf(shown: List<PaletteCommand>): List<Int> {
        // Another program's commands start afresh, and so do all when a new one was placed among those that
        // stand there: the core does that until the first of them is used. What is offered for a moment
        // only comes in front at any time.
        val last = shown.indexOfLast { it.id in rows }
        if (last < 0 || shown.take(last).any { it.id !in rows && !it.stops && !it.id.endsWith("/save-open") }) rows.clear()
        val so = IntArray(2)
        return shown.map { command ->
            rows.getOrPut(command.id) { if (so[0] <= so[1]) 0 else 1 }.also { so[it]++ }
        }
    }

    // The person's own order: list and rows agree again.
    fun pin(command: PaletteCommand, pinned: Boolean) {
        rows.clear()
        model.core.pin(command.id, pinned)
        reload()
    }

    fun hide(command: PaletteCommand, hidden: Boolean) {
        rows.clear()
        model.core.hide(command.id, hidden)
        reload()
    }

    /** Moves a pinned command to a place among the pinned ones. */
    fun movePin(command: PaletteCommand, to: Int) {
        rows.clear()
        model.core.movePin(command.id, to.coerceAtLeast(0).toUInt())
        reload()
    }
}

/** A Start button, or a shell alias that starts an agent. */
internal val PaletteCommand.starting get() = start || id.startsWith("start/")

internal val PaletteCommand.alias get() = id.startsWith("alias/")

/** A skill or an alias may be called "stop" too, and does something else. */
internal val PaletteCommand.stops get() = id.substringAfter('/') == "stop" && does is Does.Run && !alias && !starting

/** What stops has its picture also from a computer that names none. */
internal val PaletteCommand.sign get() = sign(icon) ?: Icons.Rounded.Stop.takeIf { stops }

/**
 * It stands for a key of the keyboard and does no more than that key. An "up" that starts something
 * has another hint, and one that asks for a choice or a line is no key.
 */
private val PaletteCommand.isKey get() = KEYS[id.substringAfter('/')] == hint && does is Does.Run

private val KEYS = mapOf(
    "up" to "↑", "down" to "↓", "left" to "←", "right" to "→", "word-left" to "^←", "word-right" to "^→",
    "tab" to "⇥", "escape" to "Esc",
)

/** Every command in the order of the row, then the hidden ones. A long press pins and moves. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PaletteSheet(commands: Commands, onDismiss: () -> Unit) {
    val p = kala
    var search by remember { mutableStateOf("") }
    val word = search.trim()
    val pinned = commands.entries.filter { it.pinned && !it.hidden }
    val found = commands.entries.filter {
        word.isEmpty() || it.command.name.contains(word, true) || it.command.hint.contains(word, true)
    }
    val (hidden, shown) = found.partition { it.hidden }
    // An older computer has a picture for none of an agent's commands.
    val signs = commands.entries.any { it.command.sign != null }
    KalaSheet(
        onDismiss = onDismiss, modifier = Modifier.statusBarsPadding(),
        state = rememberModalBottomSheetState(skipPartiallyExpanded = true),
    ) {
        Text(
            stringResource(R.string.commands),
            Modifier.padding(horizontal = Space.page).semantics { heading() }, style = Type.sheetTitle,
        )
        OutlinedTextField(
            search, { search = it },
            Modifier.fillMaxWidth().padding(horizontal = Space.page, vertical = Space.xs).testTag("command-search"),
            singleLine = true, shape = CircleShape, placeholder = { Text(stringResource(R.string.search)) },
        )
        // As tall as it can be, so that the field stays put while the search narrows the list.
        LazyColumn(Modifier.weight(1f).navigationBarsPadding()) {
            items(shown, key = { it.command.id }) { PaletteRow(commands, it, pinned, signs, onDismiss) }
            if (hidden.isNotEmpty()) item("hidden") { SectionLabel(stringResource(R.string.hidden)) }
            items(hidden, key = { it.command.id }) { PaletteRow(commands, it, pinned, signs, onDismiss) }
            item("hold") {
                Text(
                    stringResource(R.string.hold_to_change),
                    Modifier.padding(horizontal = Space.page, vertical = Space.m), style = Type.footnote, color = p.inkThird,
                )
            }
        }
    }
}

/** A key such as ^L says nothing that the name doesn't. */
private fun isKey(hint: String) = hint.startsWith("^") || hint.length == 1 || hint in setOf("Enter", "Esc", "Shift+Tab")

/** Runs a command with the little knock that says the tap was taken. */
@Composable
fun rememberTap(commands: Commands): (PaletteCommand, String?) -> Unit {
    val haptics = LocalHapticFeedback.current
    return remember(commands, haptics) {
        { command: PaletteCommand, value: String? ->
            haptics.performHapticFeedback(HapticFeedbackType.Confirm)
            commands.run(command, value)
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun PaletteRow(
    commands: Commands, entry: PaletteEntry, pinned: List<PaletteEntry>,
    /** Some command of the list has a picture. */
    signs: Boolean,
    onDismiss: () -> Unit,
) {
    val p = kala
    val command = entry.command
    val tap = rememberTap(commands)
    val free = commands.free
    // Without the computer a tap does nothing, and the long press stays: pinning, moving and hiding
    // are the phone's own.
    val offline = stringResource(R.string.asleep)
    var menu by remember { mutableStateOf(false) }
    val at = pinned.indexOfFirst { it.command.id == command.id }
    val pinState = stringResource(if (entry.pinned) R.string.pinned else R.string.not_pinned)
    Box {
        Row(
            Modifier
                .fillMaxWidth()
                .then(if (commands.live) Modifier else Modifier.semantics { stateDescription = offline })
                .combinedClickable(
                    onLongClickLabel = stringResource(R.string.change),
                    onLongClick = { menu = true },
                    onClick = {
                        if (free) {
                            tap(command, null)
                            onDismiss()
                        }
                    },
                )
                .heightIn(min = 52.dp)
                .padding(start = Space.page, end = Space.xs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            // The place of the picture stays free where there is none, so that the names stand in one line.
            if (signs) Box(Modifier.padding(end = Space.s).size(20.dp)) {
                command.sign?.let { Icon(it, null, Modifier.fillMaxSize(), tint = if (free) p.sageText else p.inkThird) }
            }
            Column(Modifier.weight(1f).padding(vertical = Space.xs)) {
                Text(command.name, style = Type.bodyStrong, color = if (free) p.ink else p.inkThird)
                val more = command.hint.isNotBlank() && !isKey(command.hint) && !command.hint.equals(command.name, ignoreCase = true)
                if (more) Text(command.hint, style = Type.footnote, color = p.inkThird)
            }
            Spacer(Modifier.width(Space.xs))
            IconAction(
                if (entry.pinned) Icons.Rounded.PushPin else Icons.Outlined.PushPin,
                stringResource(if (entry.pinned) R.string.unpin else R.string.pin),
                { commands.pin(command, !entry.pinned) },
                Modifier.semantics { stateDescription = pinState },
                tint = if (entry.pinned) p.sageText else p.inkThird,
                iconSize = 18.dp,
            )
        }
        DropdownMenu(menu, { menu = false }) {
            DropdownMenuItem(
                { Text(stringResource(if (entry.pinned) R.string.unpin else R.string.pin)) },
                { menu = false; commands.pin(command, !entry.pinned) },
            )
            if (at > 0) DropdownMenuItem({ Text(stringResource(R.string.move_up)) }, { menu = false; commands.movePin(command, at - 1) })
            if (at >= 0 && at < pinned.lastIndex) {
                DropdownMenuItem({ Text(stringResource(R.string.move_down)) }, { menu = false; commands.movePin(command, at + 1) })
            }
            DropdownMenuItem(
                { Text(stringResource(if (entry.hidden) R.string.show else R.string.hide)) },
                { menu = false; commands.hide(command, !entry.hidden) },
            )
        }
    }
    HorizontalDivider(Modifier.padding(start = Space.page), color = p.lineSoft)
}

/** The choices of a command that picks, or the line that a command fills in. */
@Composable
fun CommandQuestions(commands: Commands) {
    val p = kala
    commands.picking?.let { command ->
        val pick = command.does as? Does.Pick ?: return@let
        val tap = rememberTap(commands)
        KalaSheet(onDismiss = { commands.picking = null }) {
            Column(Modifier.navigationBarsPadding()) {
                Text(command.name, Modifier.padding(horizontal = Space.page).semantics { heading() }, style = Type.sheetTitle)
                if (command.hint.isNotBlank()) {
                    Text(command.hint, Modifier.padding(horizontal = Space.page), style = Type.footnote, color = p.inkThird)
                }
                LazyColumn(Modifier.padding(top = Space.s)) {
                    items(pick.choices, key = { it.id }) { choice ->
                        val on = choice.id == pick.now
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .clickable(enabled = commands.sending == null) {
                                    tap(command, choice.id)
                                    commands.picking = null
                                }
                                .heightIn(min = 56.dp)
                                .padding(horizontal = Space.page),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                if (on) Icons.Rounded.RadioButtonChecked else Icons.Rounded.RadioButtonUnchecked,
                                if (on) stringResource(R.string.chosen) else null,
                                tint = if (on) p.sageText else p.inkThird,
                            )
                            Column(Modifier.padding(start = Space.m, top = Space.xs, bottom = Space.xs)) {
                                Text(choice.name, style = Type.bodyStrong, color = if (commands.sending == null) p.ink else p.inkThird)
                                if (choice.detail.isNotBlank()) Text(choice.detail, style = Type.footnote, color = p.inkThird)
                            }
                        }
                    }
                }
            }
        }
    }
    commands.filling?.let { command ->
        val tap = rememberTap(commands)
        var text by remember(command.id) { mutableStateOf(commands.typed(command)) }
        val field = remember { FocusRequester() }
        val afterTyping = rememberAfterTyping()
        fun submit() {
            val value = text.trim()
            commands.filling = null
            if (value.isNotEmpty()) tap(command, value)
        }
        AlertDialog(
            onDismissRequest = { commands.filling = null },
            title = { Text(command.name) },
            text = {
                OutlinedTextField(
                    text, { text = it }, Modifier.focusRequester(field).testTag("fill"), singleLine = true,
                    placeholder = { Text((command.does as? Does.Fill)?.hint.orEmpty()) },
                    // What a program takes is not prose, and the keyboard's own key sends it too.
                    keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Go),
                    keyboardActions = KeyboardActions(onGo = { submit() }),
                )
                // The box asks for a line, so the keyboard comes with it.
                LaunchedEffect(command.id) { field.requestFocus() }
            },
            confirmButton = { TextAction(command.name, { afterTyping(::submit) }) },
            dismissButton = { TextAction(stringResource(R.string.cancel), { commands.filling = null }) },
        )
    }
}
