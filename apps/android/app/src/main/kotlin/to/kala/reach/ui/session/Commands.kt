// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The palette of one session: the row above the bar, the whole palette, and what running a command
// needs first (a choice, or a line of text).

package to.kala.reach.ui.session

import androidx.compose.material.icons.outlined.PushPin
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.runtime.withFrameNanos
import androidx.compose.foundation.gestures.scrollBy
import to.kala.reach.design.KalaSheet
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Apps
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
import to.kala.reach.R
import to.kala.reach.design.Chip
import to.kala.reach.design.IconAction
import to.kala.reach.design.SectionLabel
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.fadeEnd
import to.kala.reach.design.wholeIn
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onPlaced
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.SessionRef
import to.kala.reach.model.isAgent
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

    fun stop() {
        val session = model.session(ref) ?: return
        if (stopping) return
        stopping = true
        model.scope.launch {
            delay(1_000)
            stopping = false
        }
        model.interrupt(ref)
        // The Stop of what runs, where it has one: the computer says what became of it, and an
        // agent's also holds back a message that waits, which a bare Esc would let run at once.
        // A skill may be called "stop" too, so it goes by the whole name.
        val own = when {
            // A shell takes it all the time, and leaves it out of its list for the sake of this button.
            session.kind == SessionKind.SHELL -> "shell/stop"
            else -> (if (session.isAgent) "${session.app}/stop" else "screen/stop")
                .takeIf { id -> model.core.palette(ref.machine, ref.session).any { it.command.id == id } }
        }
        if (own == null) {
            model.core.press(ref.machine, ref.session, session.front, listOf(if (session.isAgent) "esc" else "ctrl+c"))
            return
        }
        pressed++
        model.scope.launch {
            try {
                model.saysIfSlow(ref) { model.core.run(ref.machine, ref.session, session.front, own, null) }
            } catch (e: Trouble) {
                model.problem = model.words(e)
            }
        }
    }

    fun pin(command: PaletteCommand, pinned: Boolean) {
        model.core.pin(command.id, pinned)
        reload()
    }

    fun hide(command: PaletteCommand, hidden: Boolean) {
        model.core.hide(command.id, hidden)
        reload()
    }

    /** Moves a pinned command to a place among the pinned ones. */
    fun movePin(command: PaletteCommand, to: Int) {
        model.core.movePin(command.id, to.coerceAtLeast(0).toUInt())
        reload()
    }
}

/** A Start button, or a shell alias that starts an agent. */
private val PaletteCommand.starting get() = start || id.startsWith("start/")

internal val PaletteCommand.alias get() = id.startsWith("alias/")

/**
 * One of the buttons of `kr` itself that stands for a key of the keyboard. A plugin's "up" may start
 * something, so it is no key.
 */
private val PaletteCommand.isKey
    get() = id.substringBefore('/') in setOf("screen", "shell", "nano") &&
        id.substringAfter('/') in
            setOf("up", "down", "left", "right", "word-left", "word-right", "tab", "escape")

/** A skill of an app, "codex/skill/notes". */
private val PaletteCommand.skill get() = id.split('/').getOrNull(1) == "skill"

/**
 * Stop while something works, then the commands by use, and at the end the whole palette.
 * [bigStarts] says that the Start buttons are on screen, and [elsewhere] which commands have keys
 * of their own there; the row leaves both out.
 */
@Composable
fun CommandRow(
    commands: Commands,
    working: Boolean,
    bigStarts: Boolean,
    openAll: () -> Unit,
    elsewhere: (String) -> Boolean = { false },
) {
    val p = kala
    val tap = rememberTap(commands)
    // While something works our own Stop comes first, so the machine's is not shown twice.
    // What is on its way shows in the row, also when it was tapped in the list and doesn't live here.
    val sent = commands.sending
    val chips = commands.shown.filter { it.command.id == sent || it.row && !elsewhere(it.command.id) }
        .map { it.command }
        .filter { !(bigStarts && it.starting) && !(working && it.id.endsWith("/stop")) }
    Row(Modifier.fillMaxWidth().padding(start = Space.xs), verticalAlignment = Alignment.CenterVertically) {
        if (working) {
            val haptics = LocalHapticFeedback.current
            Chip(
                stringResource(R.string.stop),
                {
                    haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                    commands.stop()
                },
                Modifier.padding(end = 6.dp).testTag("stop"), icon = Icons.Rounded.Stop, tinted = true,
                enabled = !commands.stopping && commands.live, busy = commands.stopping,
            )
        }
        val across = rememberLazyListState()
        var window by remember { mutableStateOf<LayoutCoordinates?>(null) }
        // Buttons that arrive in front of those already there are not left out of sight.
        LaunchedEffect(chips.firstOrNull()?.id) { across.scrollToItem(0) }
        // What is on its way is brought into the row, clear of the fade at its end.
        val fade = with(LocalDensity.current) { 24.dp.toPx() }
        LaunchedEffect(sent) {
            val at = chips.indexOfFirst { it.id == sent }
            if (at < 0) return@LaunchedEffect
            withFrameNanos {}
            val row = across.layoutInfo
            val chip = row.visibleItemsInfo.firstOrNull { it.index == at }
            if (chip == null) return@LaunchedEffect across.scrollToItem(at)
            val over = chip.offset + chip.size - row.viewportEndOffset
            if (over > -fade) across.scrollBy(over + fade)
        }
        LazyRow(
            Modifier.weight(1f).onPlaced { window = it }.fadeEnd(across), across,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            items(chips, key = { it.id }) { command ->
                Chip(
                    command.name, { tap(command, null) }, Modifier.wholeIn { window }.testTag("command-${command.id}"),
                    enabled = commands.free, busy = commands.sending == command.id, mono = command.alias,
                )
            }
        }
        IconAction(
            Icons.Rounded.Apps, stringResource(R.string.all_commands), openAll,
            Modifier.padding(horizontal = 4.dp).testTag("all-commands"), ground = p.fill, size = 40.dp,
        )
    }
}

private val Int.dp get() = androidx.compose.ui.unit.Dp(toFloat())

/** Every command: pinned first, then by use, then the hidden ones. A long press pins and moves. */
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
    val (aliases, others) = found.filter { !it.pinned && !it.hidden }.partition { it.command.alias }
    val (skills, rest) = others.partition { it.command.skill }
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
            fun group(label: Int, list: List<PaletteEntry>) {
                if (list.isEmpty()) return
                item(label) { SectionLabel(stringResource(label)) }
                items(list, key = { "$label-${it.command.id}" }) { entry ->
                    PaletteRow(commands, entry, pinned, onDismiss)
                }
            }
            group(R.string.pinned, found.filter { it.pinned && !it.hidden })
            group(R.string.most_used, rest)
            group(R.string.skills, skills)
            group(R.string.your_aliases, aliases)
            group(R.string.hidden, found.filter { it.hidden })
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
private fun PaletteRow(commands: Commands, entry: PaletteEntry, pinned: List<PaletteEntry>, onDismiss: () -> Unit) {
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
                            Column(Modifier.padding(start = Space.m)) {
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
            confirmButton = { TextAction(command.name, ::submit) },
            dismissButton = { TextAction(stringResource(R.string.cancel), { commands.filling = null }) },
        )
    }
}
