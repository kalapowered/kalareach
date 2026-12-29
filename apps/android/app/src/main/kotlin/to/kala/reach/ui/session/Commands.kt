// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The palette of one session: the row above the bar, the whole palette, and what running a command
// needs first (a choice, or a line of text).

package to.kala.reach.ui.session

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
import androidx.compose.foundation.layout.size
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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
import to.kala.reach.design.Signal
import to.kala.reach.design.SignalMark
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.fadeEnd
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.SessionRef
import to.kala.reach.model.isAgent
import uniffi.kr_core.Trouble
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.kr_core.PaletteEntry
import uniffi.kr_wire.Does
import uniffi.kr_wire.PaletteCommand

@Stable
class Commands(private val model: AppModel, val ref: SessionRef) {
    // What was used since the last time takes its new place now, and not while this is shown.
    var entries by mutableStateOf(model.core.openPalette(ref.machine, ref.session))
        private set

    /** The command waiting for its line of text, or for one of its choices. */
    var filling by mutableStateOf<PaletteCommand?>(null)
    var picking by mutableStateOf<PaletteCommand?>(null)

    /** The program that was in front when that was asked: the answer is for it and no other. */
    private var askedOf: ULong? = null

    /** The command on its way to the machine. No other can be tapped until it has been taken. */
    var sending by mutableStateOf<String?>(null)
        private set

    fun reload() {
        entries = model.core.palette(ref.machine, ref.session)
    }

    val shown get() = entries.filter { !it.hidden }

    /** Commands that start a program, shown as big buttons in an empty shell. */
    val starts get() = shown.map { it.command }.filter { it.starting }

    /** [done] is called when the command needs no more of the list it was tapped in. */
    fun run(command: PaletteCommand, value: String? = null, done: () -> Unit = {}) {
        if (sending != null) return
        val shown = model.session(ref)?.front ?: model.conversation(ref).session?.front
        if (value == null && (command.does is Does.Fill || command.does is Does.Pick)) {
            askedOf = shown
            if (command.does is Does.Fill) filling = command else picking = command
            done()
            return
        }
        val front = (if (value == null) shown else askedOf ?: shown) ?: return
        sending = command.id
        model.scope.launch {
            // Grey for a second at least, so that a quick answer can't be tapped twice, and for
            // five at most. A failure gives the buttons back at once.
            val least = launch { delay(1_000) }
            val call = async {
                try {
                    model.core.run(ref.machine, ref.session, front, command.id, value)
                    reload()
                    true
                } catch (e: Trouble) {
                    model.problem = model.words(e)
                    false
                }
            }
            if (withTimeoutOrNull(5_000) { call.await() } == false) least.cancel() else least.join()
            sending = null
            done()
        }
    }

    fun stop() {
        val session = model.session(ref) ?: return
        model.interrupt(ref)
        model.core.press(ref.machine, ref.session, session.front, listOf(if (session.isAgent) "esc" else "ctrl+c"))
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

private val PaletteCommand.alias get() = id.startsWith("alias/")

/**
 * Stop while something works, then the commands by use, and at the end the whole palette.
 * [bigStarts] says that the Start buttons are on screen, so the row leaves them out.
 */
@Composable
fun CommandRow(commands: Commands, working: Boolean, bigStarts: Boolean, openAll: () -> Unit) {
    val p = kala
    val tap = rememberTap(commands)
    // While something works our own Stop comes first, so the machine's is not shown twice.
    val chips = commands.shown.filter { it.row }.map { it.command }
        .filter { !(bigStarts && it.starting) && !(working && it.id.endsWith("/stop")) }
    Row(Modifier.fillMaxWidth().padding(start = Space.xs), verticalAlignment = Alignment.CenterVertically) {
        if (working) {
            Chip(stringResource(R.string.stop), commands::stop, Modifier.padding(end = 6.dp).testTag("stop"), icon = Icons.Rounded.Stop, tinted = true)
        }
        val across = rememberLazyListState()
        LazyRow(Modifier.weight(1f).fadeEnd(across), across, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            items(chips, key = { it.id }) { command ->
                Chip(
                    command.name, { tap(command, null) {} }, Modifier.testTag("command-${command.id}"),
                    enabled = commands.sending == null, busy = commands.sending == command.id, mono = command.alias,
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
@Composable
fun PaletteSheet(commands: Commands, title: String, onDismiss: () -> Unit) {
    val p = kala
    val pinned = commands.entries.filter { it.pinned && !it.hidden }
    val (aliases, rest) = commands.entries.filter { !it.pinned && !it.hidden }.partition { it.command.alias }
    val hidden = commands.entries.filter { it.hidden }
    var search by remember { mutableStateOf("") }
    val word = search.trim()
    val found = aliases.filter { word.isEmpty() || it.command.name.contains(word, true) || it.command.hint.contains(word, true) }
    KalaSheet(onDismiss = onDismiss) {
        LazyColumn(Modifier.navigationBarsPadding()) {
            item {
                Column(Modifier.padding(horizontal = Space.page)) {
                    Text(stringResource(R.string.program_commands, title), Modifier.semantics { heading() }, style = Type.sheetTitle)
                    Text(stringResource(R.string.hold_to_change), style = Type.footnote, color = p.inkThird)
                }
            }
            fun group(label: Int, list: List<PaletteEntry>) {
                if (list.isEmpty()) return
                item(label) { SectionLabel(stringResource(label)) }
                items(list, key = { "$label-${it.command.id}" }) { entry ->
                    PaletteRow(commands, entry, pinned, onDismiss)
                }
            }
            group(R.string.pinned, pinned)
            group(R.string.most_used, rest)
            if (aliases.isNotEmpty()) {
                item(R.string.your_aliases) { SectionLabel(stringResource(R.string.your_aliases)) }
                item("search") {
                    OutlinedTextField(
                        search, { search = it },
                        Modifier.fillMaxWidth().padding(horizontal = Space.page).testTag("alias-search"),
                        singleLine = true, placeholder = { Text(stringResource(R.string.search)) },
                    )
                }
                items(found, key = { "alias-${it.command.id}" }) { PaletteRow(commands, it, pinned, onDismiss) }
            }
            group(R.string.hidden, hidden)
        }
    }
}

/** Runs a command with the little knock that says the tap was taken. */
@Composable
fun rememberTap(commands: Commands): (PaletteCommand, String?, () -> Unit) -> Unit {
    val haptics = LocalHapticFeedback.current
    return remember(commands, haptics) {
        { command: PaletteCommand, value: String?, done: () -> Unit ->
            haptics.performHapticFeedback(HapticFeedbackType.Confirm)
            commands.run(command, value, done)
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun PaletteRow(commands: Commands, entry: PaletteEntry, pinned: List<PaletteEntry>, onDismiss: () -> Unit) {
    val p = kala
    val command = entry.command
    val tap = rememberTap(commands)
    val free = commands.sending == null
    var menu by remember { mutableStateOf(false) }
    val at = pinned.indexOfFirst { it.command.id == command.id }
    val pinState = stringResource(if (entry.pinned) R.string.pinned else R.string.not_pinned)
    Box {
        Row(
            Modifier
                .fillMaxWidth()
                .combinedClickable(
                    enabled = free,
                    onLongClickLabel = stringResource(R.string.change),
                    onLongClick = { menu = true },
                    onClick = { tap(command, null, onDismiss) },
                )
                .heightIn(min = 52.dp)
                .padding(start = Space.page, end = Space.xs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f).padding(vertical = Space.xs)) {
                Text(command.name, style = Type.bodyStrong, color = if (free) p.ink else p.inkThird)
                if (command.hint.isNotBlank()) Text(command.hint, style = Type.footnote, color = p.inkThird)
            }
            Spacer(Modifier.width(Space.xs))
            if (commands.sending == command.id) SignalMark(Signal.Working, stringResource(R.string.sending))
            IconAction(
                Icons.Rounded.PushPin, stringResource(if (entry.pinned) R.string.unpin else R.string.pin),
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
        var chosen by remember(command.id) { mutableStateOf<String?>(null) }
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
                                    chosen = choice.id
                                    tap(command, choice.id) { commands.picking = null }
                                }
                                .heightIn(min = 56.dp)
                                .padding(horizontal = Space.page),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Box(Modifier.size(24.dp), contentAlignment = Alignment.Center) {
                                if (commands.sending == command.id && chosen == choice.id) {
                                    SignalMark(Signal.Working, stringResource(R.string.sending))
                                } else {
                                    Icon(
                                        if (on) Icons.Rounded.RadioButtonChecked else Icons.Rounded.RadioButtonUnchecked,
                                        if (on) stringResource(R.string.chosen) else null,
                                        tint = if (on) p.sageText else p.inkThird,
                                    )
                                }
                            }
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
        var text by remember(command.id) { mutableStateOf("") }
        AlertDialog(
            onDismissRequest = { commands.filling = null },
            title = { Text(command.name) },
            text = {
                OutlinedTextField(
                    text, { text = it }, Modifier.testTag("fill"), singleLine = true,
                    placeholder = { Text((command.does as? Does.Fill)?.hint.orEmpty()) },
                )
            },
            confirmButton = {
                TextAction(command.name, {
                    val value = text.trim()
                    commands.filling = null
                    if (value.isNotEmpty()) tap(command, value) {}
                })
            },
            dismissButton = { TextAction(stringResource(R.string.cancel), { commands.filling = null }) },
        )
    }
}
