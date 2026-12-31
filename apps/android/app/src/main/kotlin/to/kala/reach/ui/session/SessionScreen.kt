// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One session: its name and the way to other sessions, the switch between the conversation and the
// terminal, and the view.

package to.kala.reach.ui.session

import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.activity.compose.ReportDrawnWhen
import androidx.compose.animation.Crossfade
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.viewmodel.compose.viewModel
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Motion
import to.kala.reach.design.Segmented
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.ConversationStore
import to.kala.reach.model.Ending
import to.kala.reach.model.Go
import to.kala.reach.model.SessionRef
import to.kala.reach.model.Words
import to.kala.reach.ui.rememberNow
import to.kala.reach.ui.cramped
import to.kala.reach.ui.EndQuestion
import to.kala.reach.ui.terminal.TerminalPane
import to.kala.reach.ui.home.before
import uniffi.kr_core.MachineLink
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.What
import to.kala.reach.design.MakesWay
import androidx.compose.ui.platform.LocalFocusManager

private class OpenSession(val commands: Commands, private val store: ConversationStore) : ViewModel() {
    override fun onCleared() = store.closed()
}

@Composable
fun SessionScreen(model: AppModel, ref: SessionRef) {
    val p = kala
    val store = model.conversation(ref)
    val card = model.card(ref.machine)
    val session = model.session(ref) ?: store.session
    var terminal by rememberSaveable(ref.session) { mutableStateOf(false) }
    LaunchedEffect(model.wantTerminal) {
        if (model.wantTerminal == ref) {
            terminal = true
            model.wantTerminal = null
        }
    }
    var toEnd by remember { mutableIntStateOf(0) }
    val focus = LocalFocusManager.current
    LaunchedEffect(model.wantEnd) {
        if (model.wantEnd == ref) {
            terminal = false
            // The keyboard makes way too. What was typed stays in the field.
            focus.clearFocus()
            toEnd++
            model.wantEnd = null
        }
    }
    // Only while the screen is in front: a followed session gets no push, and an answer from a
    // notification brings the connection up while the app is away.
    LifecycleStartEffect(store) {
        store.show()
        onStopOrDispose {
            store.seen()
            store.hide()
        }
    }
    SideEffect { store.front = session?.front }
    val listed = model.session(ref) != null
    LaunchedEffect(listed) { if (listed && store.ended) store.watch() }
    // The terminal shows no card, so a question for this session comes up as a sheet there.
    LaunchedEffect(ref, terminal) { model.inTerminal = if (terminal) ref else null }
    ReportDrawnWhen { store.loaded }

    Column(Modifier.fillMaxSize().background(p.ground).statusBarsPadding().navigationBarsPadding().imePadding()) {
        if (!cramped()) {
            TopBar(model, ref, session, card?.machine?.name.orEmpty(), terminal) {
                if (terminal && !it) store.isBack()
                terminal = it
            }
            LinkLine(card?.link ?: store.link)
        }
        // A session that was opened from a push may not be in the list yet.
        val missing = session == null && card?.link == MachineLink.Connected && store.loaded
        if (missing || store.ended) {
            val held = store.items.mapNotNull { item -> (item.what as? What.Said)?.takeIf { it.held }?.text }
            val typed = listOf(store.draft) + store.sending.map { it.text } + held + model.typedInCards(ref)
            Ended(model, typed.filter { it.isNotBlank() }.joinToString("\n\n"))
            return@Column
        }
        if (session == null) {
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                val starting = model.startingName(ref)
                Text(
                    if (starting != null) stringResource(R.string.starting_named, starting)
                    else stringResource(R.string.connecting_session),
                    style = Type.secondary, color = p.inkThird,
                )
            }
            return@Column
        }
        // Kept while the session is on the back stack: a file or a page that was opened from it and
        // closed again doesn't open the session anew, so the buttons keep their places.
        val commands = viewModel { OpenSession(Commands(model, ref), store) }.commands
        LaunchedEffect(session.commands, session.front) { commands.reload() }
        Crossfade(terminal, Modifier.weight(1f), animationSpec = tween(Motion.SWAP_MS), label = "view") { shown ->
            val fill = Modifier.fillMaxSize()
            when {
                shown -> TerminalPane(model, ref, session, commands, fill)
                // Not while what was started is still on its way: the conversation says that it is.
                session.kind == SessionKind.SCREEN && model.wayIn(ref) == null -> ScreenPane(model, store, session, commands, { commands.palette = true }, fill)
                else -> ConversationPane(model, store, session, commands, { commands.palette = true }, card?.machine?.home.orEmpty(), toEnd, fill)
            }
        }
        if (commands.palette) PaletteSheet(commands) { commands.palette = false }
        CommandQuestions(commands)
    }
}

@Composable
private fun TopBar(
    model: AppModel,
    ref: SessionRef,
    session: Session?,
    machine: String,
    terminal: Boolean,
    show: (Boolean) -> Unit,
) {
    val p = kala
    val res = LocalContext.current.resources
    var menu by remember { mutableStateOf(false) }
    var ending by remember { mutableStateOf<Ending?>(null) }
    val screen = model.conversation(ref).screen
    val home = model.card(ref.machine)?.machine?.home.orEmpty()
    val name = session?.let { Words.name(res, it) } ?: stringResource(R.string.session)
    // A full-screen program is known by its file.
    val isScreen = session?.kind == SessionKind.SCREEN && model.wayIn(ref) == null
    val title = if (isScreen && !screen?.title.isNullOrBlank()) screen!!.title else name
    val note = if (isScreen) stringResource(R.string.program_on, name, machine)
    else listOfNotNull(
        session?.folder?.let { Words.place(it, home) },
        machine.ifEmpty { null },
    ).joinToString(" · ")
    val others = model.sessionsFrom(ref)

    fun step(by: Int) {
        val at = others.indexOf(ref)
        if (at < 0 || others.size < 2) return
        model.go(Go.Open(others[(at + by + others.size) % others.size]))
    }
    val next = stringResource(R.string.next_session)
    val previous = stringResource(R.string.previous_session)

    // With large text or on a narrow phone the two names of the switch leave the title no room for a
    // word: they get a line of their own.
    val large = LocalDensity.current.fontScale
    val stacked = LocalConfiguration.current.screenWidthDp < 88 + 272 * large
    val switch = @Composable { place: Modifier ->
        Segmented(
            listOf(stringResource(R.string.conversation), stringResource(R.string.terminal)),
            if (terminal) 1 else 0,
            { show(it == 1) },
            place,
        )
    }
    Row(Modifier.fillMaxWidth().padding(horizontal = Space.xxs), verticalAlignment = Alignment.CenterVertically) {
        IconAction(Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.back), { model.go(Go.Back) })
        Box(Modifier.weight(1f)) {
            Column(
                Modifier
                    .fillMaxWidth()
                    .pointerInput(ref, others) {
                        var moved = 0f
                        detectHorizontalDragGestures(
                            onDragStart = { moved = 0f },
                            onDragEnd = {
                                if (moved < -48.dp.toPx()) step(1) else if (moved > 48.dp.toPx()) step(-1)
                            },
                        ) { _, amount -> moved += amount }
                    }
                    .clickable { menu = true }
                    .semantics {
                        customActions = listOf(
                            CustomAccessibilityAction(next) { step(1); true },
                            CustomAccessibilityAction(previous) { step(-1); true },
                        )
                    }
                    .heightIn(min = 52.dp)
                    .testTag("title"),
                verticalArrangement = Arrangement.Center,
            ) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        title, Modifier.weight(1f, fill = false).semantics { heading() }, style = Type.bodyStrong,
                        maxLines = 2, overflow = TextOverflow.Ellipsis,
                    )
                    Icon(Icons.Rounded.ExpandMore, null, tint = p.inkThird)
                }
                Text(note, style = Type.caption, color = p.inkThird, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            DropdownMenu(menu, { menu = false }) {
                MakesWay { menu = false }
                for (other in others.filter { it != ref }.take(12)) {
                    val s = model.session(other) ?: continue
                    DropdownMenuItem(
                        text = {
                            Column(Modifier.padding(vertical = 4.dp)) {
                                Text(Words.name(res, s), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                s.before?.let {
                                    Text(it, style = Type.caption, color = p.inkSecond, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                }
                                Text(
                                    model.card(other.machine)?.machine.let {
                                        Words.place(s.folder, it?.home.orEmpty()) + " · " + it?.name.orEmpty()
                                    },
                                    style = Type.caption, color = p.inkThird,
                                )
                            }
                        },
                        onClick = {
                            menu = false
                            model.go(Go.Open(other))
                        },
                    )
                }
                HorizontalDivider()
                DropdownMenuItem(
                    text = { Text(stringResource(R.string.end_session), color = p.danger) },
                    // Not before the phone knows what runs there: it couldn't ask.
                    enabled = session != null,
                    onClick = {
                        menu = false
                        val asked = session?.let { model.beforeEnd(ref, it) }
                        if (asked == null) model.end(ref) else ending = asked
                    },
                )
            }
        }
        if (!stacked) {
            Spacer(Modifier.width(Space.xs))
            switch(Modifier.padding(end = Space.xs))
        }
    }
    if (stacked) switch(Modifier.padding(start = Space.page, bottom = Space.xs))
    HorizontalDivider(color = p.lineSoft)
    ending?.let { EndQuestion(model, it) { ending = null } }
}

/** A quiet line when the machine isn't there. */
@Composable
private fun LinkLine(link: MachineLink) {
    val res = LocalContext.current.resources
    val now = rememberNow()
    val words = when (link) {
        MachineLink.Connected -> return
        is MachineLink.Connecting -> stringResource(R.string.reconnecting)
        is MachineLink.Offline -> stringResource(R.string.phone_offline)
        is MachineLink.Away -> stringResource(R.string.offline_reconnects, Words.ago(res, link.since, now))
        MachineLink.Removed -> stringResource(R.string.removed_there)
        MachineLink.UpdateApp -> stringResource(R.string.update_app)
    }
    Text(
        words,
        Modifier.fillMaxWidth().background(kala.fill).padding(horizontal = Space.page, vertical = 6.dp)
            .semantics { liveRegion = LiveRegionMode.Polite },
        style = Type.footnote, color = kala.inkSecond, textAlign = TextAlign.Center,
    )
}

@Composable
private fun Ended(model: AppModel, unsent: String) {
    Column(
        Modifier.fillMaxSize().padding(Space.xl),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(stringResource(R.string.session_ended), style = Type.body, textAlign = TextAlign.Center)
        Unsent(unsent, Modifier.padding(top = Space.m))
        KalaButton(stringResource(R.string.back), { model.go(Go.Back) }, Modifier.padding(top = Space.m), height = 48.dp)
    }
}
