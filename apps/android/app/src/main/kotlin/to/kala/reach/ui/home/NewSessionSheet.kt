// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Starting a session: where, in which folder, what, and whether a window opens there too.

package to.kala.reach.ui.home

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import to.kala.reach.R
import to.kala.reach.design.KalaButton
import to.kala.reach.design.KalaSheet
import to.kala.reach.design.Radius
import to.kala.reach.design.SectionLabel
import to.kala.reach.design.Space
import to.kala.reach.design.SwitchRow
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.NewSession
import to.kala.reach.model.Words
import uniffi.kr_core.MachineCard
import uniffi.kr_core.MachineLink
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import to.kala.reach.design.FolderText
import uniffi.kr_core.Trouble
import to.kala.reach.design.Beside
import to.kala.reach.design.lastPart
import to.kala.reach.design.widthOf

@Composable
fun NewSessionSheet(model: AppModel, request: NewSession) {
    val p = kala
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val connected = model.machines.filter { it.link == MachineLink.Connected }
    // The one asked for, else where something was started last, else the first that answers.
    var machine by remember(request) {
        val last = model.prefs.lastMachine
        val usual = connected.firstOrNull { it.machine.id == last } ?: connected.firstOrNull()
        mutableStateOf(request.machine ?: usual?.machine?.id)
    }
    // What was asked for, else what was started here last (the empty string is the shell), else the first agent.
    var app by remember(request, machine) {
        val last = machine?.let(model.prefs::lastApp)
        val usual = if (last != null) last.ifEmpty { null } else machine?.let(model::card)?.apps?.firstOrNull { it.agent }?.id
        mutableStateOf(request.app ?: usual)
    }
    var folder by remember(machine) { mutableStateOf(machine?.let(model.prefs::lastFolder)) }
    var window by remember { mutableStateOf(model.prefs.openWindow) }
    val card = machine?.let(model::card)
    // What the machine no longer has counts as a plain terminal, in the list and in what is asked for.
    val chosen = card?.apps?.firstOrNull { it.id == app }

    // What was said of the last try is about what was chosen then.
    LaunchedEffect(machine, app, folder) { model.notStarted = null }

    val haptics = LocalHapticFeedback.current
    // A phone held sideways has little height: there only the button stays put.
    val short = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.height.toDp() } < 480.dp
    val windowChoice: @Composable () -> Unit = {
        if (card != null && card.machine.canShowWindows) {
            SwitchRow(
                stringResource(R.string.open_window),
                stringResource(if (window) R.string.window_opens else R.string.window_stays_out, card.machine.name),
                window,
            ) {
                window = it
                model.prefs.openWindow = it
            }
        }
    }
    // Never up to the status bar: the sheet stays a sheet.
    KalaSheet(onDismiss = { model.newSession = null }, state = sheet, modifier = Modifier.statusBarsPadding()) {
        Column(Modifier.navigationBarsPadding()) {
            Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) {
                Text(
                    stringResource(R.string.new_session),
                    Modifier.padding(horizontal = Space.page).semantics { heading() }, style = Type.sheetTitle,
                )
                if (connected.isEmpty()) {
                    Text(stringResource(R.string.no_machine_reachable), Modifier.padding(Space.page), style = Type.body)
                } else {
                    Machines(model, machine) { machine = it }
                    if (card != null) {
                        Folders(model, card, folder) { folder = it }
                        SectionLabel(stringResource(R.string.start))
                        Starts(card, chosen?.id) { picked ->
                            app = picked
                            if (card.apps.any { it.id == picked && it.new }) model.core.appSeen(card.machine.id, picked!!)
                        }
                        if (card.apps.none { it.agent }) {
                            Text(
                                stringResource(R.string.no_agent_installed),
                                Modifier.padding(horizontal = Space.page, vertical = Space.xs),
                                style = Type.secondary, color = p.inkSecond,
                            )
                        }
                    }
                }
                if (short) windowChoice()
            }
            val id = machine
            if (card != null && id != null) {
                // The window choice and the button stay in view, however long the list above is.
                if (!short) windowChoice()
                model.notStarted?.let {
                    Text(
                        it,
                        Modifier.padding(horizontal = Space.page).padding(top = Space.xs)
                            .semantics { liveRegion = LiveRegionMode.Assertive },
                        style = Type.secondary, color = p.danger,
                    )
                }
                KalaButton(
                    chosen?.let { stringResource(R.string.start_named, it.name) } ?: stringResource(R.string.new_terminal),
                    {
                        haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                        model.startSession(id, chosen?.id, folder)
                    },
                    Modifier.fillMaxWidth().padding(horizontal = Space.page, vertical = Space.s).testTag("start"),
                    enabled = model.starting == null && card.link == MachineLink.Connected,
                    busy = model.starting == id,
                )
            }
        }
    }
}

@Composable
private fun Machines(model: AppModel, selected: String?, onSelect: (String) -> Unit) {
    val p = kala
    // In the dark the lighter fill hardly shows against the sheet.
    val rest = if (p.dark) p.fillStrong else p.fill
    val res = androidx.compose.ui.platform.LocalContext.current.resources
    SectionLabel(stringResource(R.string.machine))
    Row(
        Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = Space.page),
        horizontalArrangement = Arrangement.spacedBy(Space.xs),
    ) {
        for (card in model.machines) {
            val on = card.machine.id == selected
            val ready = card.link == MachineLink.Connected
            Column(
                Modifier
                    .clip(RoundedCornerShape(Radius.card))
                    .background(if (on) p.sageTint else rest)
                    .border(BorderStroke(1.dp, if (on) p.sageText else rest), RoundedCornerShape(Radius.card))
                    .selectable(on, enabled = ready, role = Role.RadioButton) { onSelect(card.machine.id) }
                    .heightIn(min = 52.dp)
                    .padding(horizontal = Space.m, vertical = Space.xs),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(card.machine.name, style = Type.secondaryStrong, color = if (ready) p.ink else p.inkThird, maxLines = 1)
                Text(
                    if (ready) Words.os(res, card.machine.os) else stringResource(R.string.asleep),
                    style = Type.caption, color = p.inkThird,
                )
            }
        }
    }
}

@Composable
private fun Folders(model: AppModel, card: MachineCard, selected: String?, onSelect: (String?) -> Unit) {
    val p = kala
    val id = card.machine.id
    var recent by remember(id) { mutableStateOf(listOfNotNull(model.prefs.lastFolder(id))) }
    var typing by remember(id) { mutableStateOf(false) }
    var field by remember(id) { mutableStateOf(TextFieldValue()) }
    var found by remember(id) { mutableStateOf(listOf<String>()) }
    val like = field.text
    // What is in the field is what starts, and the list shows what is in it.
    fun browse(path: String) {
        field = TextFieldValue(path, TextRange(path.length))
    }
    LaunchedEffect(id) {
        runCatching { model.core.folders(id, "") }.onSuccess { list ->
            recent = (listOfNotNull(model.prefs.lastFolder(id)) + list).distinct().take(4)
        }
    }
    LaunchedEffect(id, like) {
        if (like.isBlank()) {
            found = emptyList()
            return@LaunchedEffect
        }
        delay(150)
        found = try {
            model.core.folders(id, like)
        } catch (e: Trouble) {
            emptyList()
        }
    }
    SectionLabel(stringResource(R.string.folder))
    val home = card.machine.home
    // With nothing used here before, the home folder is where a session starts.
    val usual = if (model.prefs.lastFolder(id) == null) listOf(home) else emptyList()
    val rows = if (typing) found else (listOfNotNull(selected) + usual + recent).distinct().take(4)
    if (typing) {
        val focus = remember { FocusRequester() }
        LaunchedEffect(Unit) { focus.requestFocus() }
        OutlinedTextField(
            field, { field = it; onSelect(it.text.ifBlank { null }) },
            Modifier.fillMaxWidth().padding(horizontal = Space.page).focusRequester(focus).testTag("folder"),
            textStyle = Type.mono, singleLine = true,
            placeholder = { Text(stringResource(R.string.folder_hint), style = Type.mono) },
            // A path is not prose.
            keyboardOptions = KeyboardOptions(
                capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false, keyboardType = KeyboardType.Uri),
        )
    }
    Column {
        for (path in rows) {
            val on = path == selected || (selected == null && !typing && path == home)
            Row(
                Modifier
                    .fillMaxWidth()
                    .selectable(on, role = Role.RadioButton) {
                        onSelect(path)
                        // While browsing, a tap goes into the folder.
                        if (typing) {
                            // The rows of the folder that was left can't be tapped by mistake.
                            found = emptyList()
                            browse("${Words.folder(path, home)}/")
                        }
                    }
                    .heightIn(min = 48.dp)
                    .padding(horizontal = Space.page),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(Modifier.width(28.dp)) { if (on) Icon(Icons.Rounded.Check, null, tint = p.sageText) }
                val shown = Words.folder(path, home)
                if (path == model.prefs.lastFolder(id)) {
                    Beside(
                        Modifier.weight(1f), firstNeeds = widthOf(lastPart(shown), Type.mono),
                        first = { FolderText(shown, Type.mono) },
                        second = { Text(stringResource(R.string.used_last), style = Type.footnote, color = p.inkThird) },
                    )
                } else {
                    FolderText(shown, Type.mono, Modifier.weight(1f))
                }
            }
            HorizontalDivider(Modifier.padding(start = Space.page + 28.dp), color = p.lineSoft)
        }
    }
    if (!typing) {
        TextAction(
            stringResource(R.string.another_folder),
            {
                typing = true
                browse("~/")
                onSelect(home)
            },
            Modifier.padding(horizontal = Space.s), icon = Icons.Rounded.Folder,
        )
    }
}

private const val AT_FIRST = 6

private data class Start(val id: String?, val name: String, val hint: String, val new: Boolean)

/** The programs of this machine, two in a row: the six most used, and the rest behind More. */
@Composable
private fun Starts(card: MachineCard, selected: String?, onSelect: (String?) -> Unit) {
    val p = kala
    val rest = if (p.dark) p.fillStrong else p.fill
    var all by remember(card.machine.id) { mutableStateOf(false) }
    val terminal = Start(null, stringResource(R.string.terminal), "", new = false)
    // The machine's apps come with the most used first. A plain terminal is always among the six.
    val apps = card.apps.map { Start(it.id, it.name, it.hint, it.new) }
    var few = apps.take(AT_FIRST - 1)
    if (selected != null && few.none { it.id == selected }) few = few.dropLast(1) + apps.filter { it.id == selected }
    val choices = (if (all) apps else few) + terminal
    Column(Modifier.padding(horizontal = Space.page), verticalArrangement = Arrangement.spacedBy(Space.xs)) {
        for (pair in choices.chunked(2)) {
            Row(horizontalArrangement = Arrangement.spacedBy(Space.xs)) {
                for ((id, name, hint, new) in pair) {
                    val on = id == selected
                    Box(
                        Modifier
                            .weight(1f)
                            .clip(RoundedCornerShape(Radius.card))
                            .background(if (on) p.sageTint else rest)
                            .border(BorderStroke(1.dp, if (on) p.sageText else rest), RoundedCornerShape(Radius.card))
                            .selectable(on, role = Role.RadioButton) { onSelect(id) }
                            .heightIn(min = 52.dp)
                            .padding(Space.xs),
                        contentAlignment = Alignment.Center,
                    ) {
                        Column(horizontalAlignment = Alignment.CenterHorizontally) {
                            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                Text(
                                    name, Modifier.weight(1f, fill = false).alignByBaseline(),
                                    style = Type.secondaryStrong, maxLines = 2,
                                )
                                if (new) {
                                    Text(
                                        stringResource(R.string.new_mark), Modifier.alignByBaseline(),
                                        style = Type.caption, fontWeight = FontWeight.Bold, color = p.sageText,
                                    )
                                }
                            }
                            if (hint.isNotBlank()) {
                                Text(hint, style = Type.caption, color = p.inkThird, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }
                }
                if (pair.size == 1) Spacer(Modifier.weight(1f))
            }
        }
    }
    if (!all && apps.size > few.size) {
        TextAction(stringResource(R.string.more), { all = true }, Modifier.padding(horizontal = Space.s))
    }
}
