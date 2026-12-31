// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every machine with what runs on it: needs you first, then working, then the rest.

package to.kala.reach.ui.home

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.WifiOff
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.SwipeToDismissBoxValue
import androidx.compose.material3.Text
import androidx.compose.material3.rememberSwipeToDismissBoxState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Radius
import to.kala.reach.design.Signal
import to.kala.reach.design.SignalMark
import to.kala.reach.design.TextAction
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.Wordmark
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Ending
import to.kala.reach.model.Go
import to.kala.reach.model.JoinKind
import to.kala.reach.model.JoinRequest
import to.kala.reach.model.needsYou
import to.kala.reach.model.newComputers
import to.kala.reach.model.page
import to.kala.reach.model.shownMachines
import to.kala.reach.model.tookThisPhoneOff
import to.kala.reach.model.NewSession
import to.kala.reach.model.SessionRef
import to.kala.reach.model.Words
import to.kala.reach.ui.EndQuestion
import to.kala.reach.ui.rememberNow
import uniffi.kr_core.MachineCard
import uniffi.kr_core.MachineLink
import uniffi.kr_wire.InstalledApp
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionState
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback

/** So many of the sessions used last always stand there. Behind them only what is quiet folds. */
private const val ALWAYS = 5

private fun quiet(session: Session) = session.state is SessionState.Idle || session.state is SessionState.Finished

@Composable
fun MachinesList(model: AppModel, modifier: Modifier) {
    val now = rememberNow()
    var opened by rememberSaveable { mutableStateOf(listOf<String>()) }
    var ending by remember { mutableStateOf<Ending?>(null) }
    val list = rememberLazyListState()
    LaunchedEffect(model.newest) { if (model.welcome) list.scrollToItem(0) }

    LazyColumn(modifier, state = list, contentPadding = PaddingValues(bottom = 96.dp)) {
        item("title") { PageTitle(stringResource(R.string.machines), summary(model)) }
        for (card in model.shownMachines.sortedByDescending { it.machine.id == model.newest }) {
            val id = card.machine.id
            item("m-$id") { MachineHeader(model, card, now) }
            if (model.isShut(card)) continue
            val fresh = card.apps.firstOrNull { it.new && it.agent }
            if (model.welcome && id == model.newest) {
                item("p-$id") { Paired(model, card) }
            } else if (fresh != null && card.link == MachineLink.Connected) {
                item("n-$id") { NewApp(model, card, fresh) }
            }
            val rest = card.sessions.drop(ALWAYS).filter(::quiet)
            // A row that says "1 more" takes the place of the one.
            val fold = rest.size > 1
            val open = id in opened
            val shown = if (fold && !open) card.sessions - rest.toSet() else card.sessions
            if (card.sessions.isEmpty() && card.link == MachineLink.Connected) {
                item("e-$id") {
                    Text(
                        stringResource(R.string.nothing_runs),
                        Modifier.padding(start = Space.page, end = Space.page, top = Space.xs, bottom = Space.s),
                        style = Type.secondary, color = kala.inkThird,
                    )
                }
            }
            items(shown, key = { "s-$id-${it.id}" }) { session ->
                val ref = SessionRef(id, session.id)
                Swipeable(
                    onEnd = {
                        val asked = model.beforeEnd(ref, session)
                        if (asked == null) model.end(ref) else ending = asked
                    },
                ) {
                    SessionRow(
                        session, card.asks.firstOrNull { it.session == session.id && it.page == null }, card.machine.home, now,
                        { model.go(Go.Open(ref)) }, selected = model.onScreen == ref,
                    )
                }
                HorizontalDivider(Modifier.padding(start = Space.rowText + 8.dp), color = kala.lineSoft)
            }
            if (fold) {
                item("f-$id") {
                    val count = rest.size
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .clickable { opened = if (open) opened - id else opened + id }
                            .heightIn(min = 48.dp)
                            .padding(start = Space.rowText + 8.dp, end = Space.page),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            pluralStringResource(R.plurals.idle_or_finished, count, count),
                            Modifier.weight(1f), style = Type.secondary, color = kala.inkSecond,
                        )
                        Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, tint = kala.inkThird)
                    }
                }
            }
        }
        items(model.newComputers, key = { "a-${it.id}" }) { device ->
            Row(
                Modifier.fillMaxWidth().padding(top = Space.m).heightIn(min = 56.dp)
                    .padding(start = Space.page, end = Space.s),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(Modifier.weight(1f)) {
                    Text(device.name, style = Type.title, color = kala.inkThird, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    val gone = model.tookThisPhoneOff(device.id)
                    val note = if (gone) R.string.removed_from_it else R.string.signed_in_to_your_account
                    Text(stringResource(note), style = Type.footnote, color = kala.inkThird)
                }
                val add = stringResource(R.string.add_named, device.name)
                TextAction(
                    stringResource(R.string.add),
                    { model.join = JoinRequest(JoinKind.Computer(device)) },
                    Modifier.testTag("add-account-${device.name}").semantics { contentDescription = add },
                )
            }
        }
        item("add") {
            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(top = Space.l)
                    .clickable { model.go(Go.Pair(scan = true)) }
                    .heightIn(min = 56.dp)
                    .padding(horizontal = Space.page),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                // The mark is on the left: the button "New session" floats over the right end.
                Icon(Icons.Rounded.QrCodeScanner, null, tint = kala.sageText)
                Text(
                    stringResource(R.string.add_machine), Modifier.padding(start = Space.s),
                    style = Type.bodyStrong, color = kala.sageText,
                )
            }
        }
    }

    ending?.let { EndQuestion(model, it) { ending = null } }
}

/** The machine that has just been paired, with its coding agent one tap away. */
@Composable
private fun Paired(model: AppModel, card: MachineCard) {
    val id = card.machine.id
    val app = card.apps.firstOrNull { it.agent }
    Offer(
        stringResource(R.string.is_paired, card.machine.name),
        app?.let { stringResource(R.string.start_named, it.name) } ?: stringResource(R.string.new_terminal),
        enabled = card.link == MachineLink.Connected && model.starting == null,
        busy = model.starting == id,
        onStart = { model.startSession(id, app?.id, model.prefs.lastFolder(id)) },
        onLater = { model.welcome = false },
    )
}

/** A coding agent that the machine has had installed since the person last looked. */
@Composable
private fun NewApp(model: AppModel, card: MachineCard, app: InstalledApp) {
    val id = card.machine.id
    Offer(
        stringResource(R.string.app_now_on, app.name, card.machine.name),
        stringResource(R.string.start_named, app.name),
        enabled = model.starting == null,
        busy = model.starting == id,
        // The offer goes once it was taken up, so a start that failed can be tried again.
        onStart = { model.startSession(id, app.id, model.prefs.lastFolder(id)) },
        onLater = { model.core.appSeen(id, app.id) },
    )
}

/** A short word about a machine, with the one thing to do about it. */
@Composable
private fun Offer(title: String, start: String, enabled: Boolean, busy: Boolean, onStart: () -> Unit, onLater: () -> Unit) {
    val haptics = LocalHapticFeedback.current
    Column(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = Space.page, vertical = Space.xs)
            .clip(RoundedCornerShape(Radius.card))
            .background(kala.fill)
            .padding(start = Space.m, end = Space.xs, top = Space.s, bottom = Space.xs),
    ) {
        Text(title, style = Type.secondaryStrong)
        // One under the other where large text leaves no room beside.
        FlowRow(
            Modifier.padding(top = Space.xs), horizontalArrangement = Arrangement.spacedBy(Space.xs),
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            KalaButton(
                start,
                {
                    haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                    onStart()
                },
                height = 40.dp, style = Type.secondaryStrong, enabled = enabled, busy = busy,
            )
            TextAction(stringResource(R.string.not_now), onLater, color = kala.inkSecond)
        }
    }
}

/** "1 needs you, 2 working", and nothing when there is nothing to say. */
@Composable
private fun summary(model: AppModel): String? {
    val sessions = model.machines.flatMap { it.sessions }
    // A question of a computer that is offline can't be answered now, and doesn't count.
    val needs = model.machines.filter { it.link == MachineLink.Connected }.sumOf { card -> card.sessions.count { it.needsYou } }
    val working = sessions.count { it.state is SessionState.Working && !it.needsYou }
    val parts = listOfNotNull(
        if (needs > 0) pluralStringResource(R.plurals.count_needs_you, needs, needs) else null,
        if (working > 0) pluralStringResource(R.plurals.count_working, working, working) else null,
    )
    return parts.joinToString(", ").ifEmpty { null }
}

@Composable
fun PageTitle(title: String, note: String? = null) {
    Column(Modifier.fillMaxWidth().padding(start = Space.page, end = Space.page, top = Space.xs, bottom = Space.xs)) {
        Wordmark()
        Text(title, Modifier.padding(top = Space.xs).semantics { heading() }, style = Type.pageTitle)
        if (note != null) Text(note, style = Type.secondary, color = kala.inkSecond)
    }
}

/** How a machine stands, in one line. */
@Composable
fun machineStanding(card: MachineCard, now: Long): String {
    val res = LocalContext.current.resources
    return when (val link = card.link) {
        MachineLink.Connected -> Words.os(res, card.machine.os)
        is MachineLink.Connecting -> stringResource(R.string.connecting)
        is MachineLink.Offline -> stringResource(R.string.phone_offline)
        is MachineLink.Away -> stringResource(R.string.away_since, Words.ago(res, link.since, now))
        MachineLink.Removed -> stringResource(R.string.removed_there)
        MachineLink.UpdateApp -> stringResource(R.string.update_app)
    }
}

@Composable
private fun MachineHeader(model: AppModel, card: MachineCard, now: Long) {
    val p = kala
    val away = card.link is MachineLink.Away
    Row(
        Modifier
            .fillMaxWidth()
            .padding(top = Space.m)
            .clickable { model.go(Go.Machine(card.machine.id)) }
            .heightIn(min = 56.dp)
            .padding(start = Space.page, end = Space.s)
            .testTag("machine-${card.machine.name}"),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    card.machine.name,
                    Modifier.weight(1f, fill = false).semantics { heading() },
                    style = Type.title, color = if (away) p.inkThird else p.ink, maxLines = 2, overflow = TextOverflow.Ellipsis,
                )
                Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, tint = p.inkThird)
            }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                if (away) SignalMark(Signal.Offline, null)
                if (card.link is MachineLink.Offline) Icon(Icons.Rounded.WifiOff, null, Modifier.size(14.dp), tint = p.inkThird)
                Text(
                    machineStanding(card, now), style = Type.footnote,
                    color = if (card.link == MachineLink.Removed) p.danger else p.inkThird,
                )
            }
        }
        // With one machine, "New session" at the bottom says the same.
        if (card.link == MachineLink.Connected && model.machines.size > 1) {
            IconAction(
                Icons.Rounded.Add, stringResource(R.string.new_session_on, card.machine.name),
                { model.newSession = NewSession(card.machine.id) },
                ground = p.fill, size = 48.dp, tint = p.sageText,
            )
        }
    }
}

/** Swiping a row to the left ends its session. TalkBack offers the same as an action. */
@Composable
internal fun Swipeable(onEnd: () -> Unit, content: @Composable () -> Unit) {
    val p = kala
    val state = rememberSwipeToDismissBoxState()
    val end = stringResource(R.string.end_session)
    val scope = rememberCoroutineScope()
    val ends by rememberUpdatedState(onEnd)
    // The box runs a new onDismiss again for a row that still counts as swiped, so it is given one and
    // the same: an update of the list would otherwise end the session a second time.
    val dismiss = remember(state) {
        { _: SwipeToDismissBoxValue ->
            ends()
            scope.launch { state.reset() }
            Unit
        }
    }
    SwipeToDismissBox(
        state = state,
        enableDismissFromStartToEnd = false,
        // Once the row has settled, or the finger's own movement would end the way back.
        onDismiss = dismiss,
        modifier = Modifier.semantics {
            customActions = listOf(CustomAccessibilityAction(end) { onEnd(); true })
        },
        backgroundContent = {
            Row(
                Modifier.fillMaxSize().background(p.fillStrong).padding(end = Space.page),
                horizontalArrangement = Arrangement.End,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(Icons.Rounded.Close, null, Modifier.size(20.dp), tint = p.danger)
                Spacer(Modifier.width(Space.xs))
                Text(end, style = Type.secondaryStrong, color = p.danger)
            }
        },
    ) { content() }
}
