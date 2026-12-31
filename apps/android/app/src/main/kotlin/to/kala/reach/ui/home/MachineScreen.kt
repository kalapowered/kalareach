// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One machine: what runs on it, the phones that can get in, and what to do with it.

package to.kala.reach.ui.home

import to.kala.reach.design.fadeBottom
import androidx.compose.foundation.lazy.rememberLazyListState
import android.content.res.Resources
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.PlainRow
import to.kala.reach.design.SectionLabel
import to.kala.reach.design.Space
import to.kala.reach.design.SwitchRow
import to.kala.reach.design.TextAction
import to.kala.reach.design.TitleAndNote
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.NewSession
import to.kala.reach.model.SessionRef
import to.kala.reach.model.Words
import to.kala.reach.model.page
import to.kala.reach.ui.Confirm
import to.kala.reach.ui.ProblemLine
import to.kala.reach.ui.rememberNow
import uniffi.kr_core.MachineLink
import uniffi.kr_core.Trouble
import uniffi.kr_wire.MachineSettings
import uniffi.kr_wire.Phone

/** When another phone was last used; for this one, when it was paired. */
private fun phoneUse(res: Resources, phone: Phone, now: Long): String {
    val seen = phone.seen
    return when {
        !phone.`this` && phone.here -> res.getString(R.string.connected_now)
        !phone.`this` && seen != null -> res.getString(R.string.last_used_ago, Words.ago(res, seen, now))
        else -> res.getString(R.string.paired_ago, Words.ago(res, phone.paired, now))
    }
}

@Composable
fun MachineScreen(model: AppModel, id: String) {
    val card = model.card(id)
    if (card == null) {
        LaunchedEffect(Unit) { model.go(Go.Back) }
        return
    }
    val p = kala
    val res = LocalContext.current.resources
    val now = rememberNow()
    val connected = card.link == MachineLink.Connected
    var phones by remember(id) { mutableStateOf<List<Phone>?>(null) }
    var removingPhone by remember { mutableStateOf<Phone?>(null) }
    var removing by remember { mutableStateOf(false) }
    var renaming by remember { mutableStateOf<String?>(null) }
    var adding by remember { mutableStateOf(false) }
    var details by remember(id) { mutableStateOf(false) }
    var reload by remember { mutableStateOf(0) }

    LaunchedEffect(id, connected, reload) {
        if (!connected) return@LaunchedEffect
        // Only what went wrong there: that the person left the page meanwhile is no failure.
        try {
            phones = model.core.phones(id)
        } catch (e: Trouble) {
            model.problem = model.words(e)
        }
    }

    Column(Modifier.fillMaxSize().background(p.ground).statusBarsPadding()) {
        Row(Modifier.padding(horizontal = Space.xs), verticalAlignment = Alignment.CenterVertically) {
            IconAction(Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.back), { model.go(Go.Back) })
        }
        val list = rememberLazyListState()
        LazyColumn(Modifier.weight(1f).fadeBottom(list.canScrollForward), state = list) {
            item {
                Column(Modifier.padding(horizontal = Space.page)) {
                    Text(card.machine.name, Modifier.semantics { heading() }, style = Type.pageTitle)
                    Text(
                        if (connected) stringResource(R.string.on_and_reachable, Words.os(res, card.machine.os))
                        else machineStanding(card, now),
                        style = Type.secondary, color = p.inkSecond,
                    )
                }
            }
            if (card.link is MachineLink.Away) {
                item {
                    Text(
                        stringResource(R.string.nothing_while_asleep),
                        Modifier.padding(horizontal = Space.page, vertical = Space.m), style = Type.body,
                    )
                }
            }
            if (card.sessions.isNotEmpty()) {
                item { SectionLabel(stringResource(if (connected) R.string.running else R.string.last_had)) }
                items(card.sessions, key = { it.id }) { session ->
                    SessionRow(
                        session, card.asks.firstOrNull { it.session == session.id && it.page == null }, card.machine.home, now,
                        { model.go(Go.Open(SessionRef(id, session.id))) }, faded = !connected,
                    )
                    HorizontalDivider(Modifier.padding(start = Space.rowText + 8.dp), color = p.lineSoft)
                }
            }
            if (connected) {
                // Only once the machine has said who they are: never an empty list for a moment.
                phones?.let { list ->
                    item { SectionLabel(stringResource(R.string.phones_that_control)) }
                    items(list, key = { "p-${it.id}" }) { phone ->
                        PlainRow(
                            trailing = if (phone.`this`) null else {
                                { TextAction(stringResource(R.string.remove), { removingPhone = phone }, color = p.danger) }
                            },
                        ) {
                            TitleAndNote(
                                if (phone.`this`) stringResource(R.string.this_phone, phone.name) else phone.name,
                                phoneUse(res, phone, now),
                            )
                        }
                    }
                    item {
                        PlainRow(onClick = { adding = true }) {
                            Text(stringResource(R.string.add_phone), style = Type.bodyStrong, color = p.sageText)
                        }
                    }
                }
                item { SectionLabel(stringResource(R.string.this_machine)) }
                item {
                    SwitchRow(
                        stringResource(R.string.awake_on_battery), stringResource(R.string.awake_on_battery_note),
                        card.machine.settings.awakeOnBattery,
                    ) { on -> model.attempt { model.core.setSettings(id, MachineSettings(on)) } }
                }
                item {
                    PlainRow(onClick = { renaming = card.machine.name }) {
                        Text(stringResource(R.string.rename), style = Type.body)
                    }
                }
            }
            item {
                PlainRow(
                    onClick = { details = !details },
                    trailing = { Icon(if (details) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, tint = p.inkThird) },
                ) { Text(stringResource(R.string.details), style = Type.body) }
            }
            if (details) {
                item { PlainRow { TitleAndNote(stringResource(R.string.system), card.machine.system) } }
                item { PlainRow { TitleAndNote(stringResource(R.string.kr_program), card.machine.version) } }
            }
            item {
                TextAction(
                    stringResource(R.string.remove_named, card.machine.name), { removing = true },
                    Modifier.padding(horizontal = Space.s, vertical = Space.m), color = p.danger,
                )
            }
        }
        ProblemLine(model)
        if (connected) {
            KalaButton(
                stringResource(R.string.new_session_on, card.machine.name),
                { model.newSession = NewSession(id) },
                Modifier.fillMaxWidth().padding(horizontal = Space.page, vertical = Space.s),
            )
        }
        Column(Modifier.navigationBarsPadding()) {}
    }

    if (removing) {
        Confirm(
            stringResource(R.string.remove_named_ask, card.machine.name),
            stringResource(R.string.remove_machine_body),
            stringResource(R.string.remove),
            onDismiss = { removing = false },
        ) {
            model.go(Go.Home)
            model.attempt { model.core.removeMachine(id) }
        }
    }
    removingPhone?.let { phone ->
        Confirm(
            stringResource(R.string.remove_named_ask, phone.name),
            stringResource(R.string.remove_phone_body, card.machine.name),
            stringResource(R.string.remove),
            onDismiss = { removingPhone = null },
        ) {
            model.attempt {
                model.core.removePhone(id, phone.id)
                reload++
            }
        }
    }
    renaming?.let { name ->
        AlertDialog(
            onDismissRequest = { renaming = null },
            title = { Text(stringResource(R.string.rename)) },
            text = { OutlinedTextField(name, { renaming = it }, singleLine = true) },
            confirmButton = {
                TextAction(stringResource(R.string.save), {
                    val next = name.trim()
                    renaming = null
                    if (next.isNotEmpty()) model.attempt { model.core.renameMachine(id, next) }
                })
            },
            dismissButton = { TextAction(stringResource(R.string.cancel), { renaming = null }) },
        )
    }
    if (adding) {
        AlertDialog(
            onDismissRequest = { adding = false },
            title = { Text(stringResource(R.string.add_phone)) },
            text = { Text(stringResource(R.string.add_phone_body, card.machine.name)) },
            confirmButton = { TextAction(stringResource(R.string.ok), { adding = false }) },
        )
    }
}
