// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The conversation, and under it, in one stack that nothing can push away: what waits for an
// answer, the row of commands, and the bar.

package to.kala.reach.ui.session

import android.os.SystemClock
import android.view.accessibility.AccessibilityManager
import androidx.compose.foundation.focusable
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.Does
import uniffi.kr_wire.Item
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.Icons
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.interaction.DragInteraction
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListLayoutInfo
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.KalaButton
import to.kala.reach.design.LocalReducedMotion
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.fadeBottom
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.page
import to.kala.reach.model.ConversationStore
import to.kala.reach.model.Words
import to.kala.reach.model.isAgent
import to.kala.reach.model.working
import to.kala.reach.ui.cramped
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import to.kala.reach.ui.rememberToday
import to.kala.reach.ui.ProblemLine
import to.kala.reach.ui.asks.AskCard
import uniffi.kr_core.MachineLink
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.SessionState
import uniffi.kr_wire.What

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ConversationPane(
    model: AppModel,
    store: ConversationStore,
    session: Session,
    commands: Commands,
    openPalette: () -> Unit,
    home: String,
    /** Goes up when the end is asked for. */
    toEnd: Int,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val res = context.resources
    val list = rememberLazyListState()
    val scope = rememberCoroutineScope()
    val reduced = LocalReducedMotion.current
    val shell = session.kind == SessionKind.SHELL
    // Kept with the list's own place, or a page that was opened from further up would come back at the end.
    var following by rememberSaveable { mutableStateOf(true) }
    // The row that was opened or closed last, until the person scrolls or the end is followed again.
    var tapped by remember { mutableStateOf<Tapped?>(null) }
    // Something arrived while the person was reading further up.
    var unread by remember { mutableStateOf(false) }
    val cards = model.cards(store.ref)
    val inCard = cards.firstOrNull()?.id
    // What failed or waits since a card is up: it stands under the card, for with the keyboard up there
    // is no room above it, and the words would be gone from the field without a trace. Also what was under
    // way or waited when the card came, and also once the next question has taken the card's place.
    val before = remember(inCard != null) { store.sending.filter { it.failed != null }.mapTo(HashSet()) { it.id } }
    val past = store.sending.lastOrNull { it.id !in before && (it.failed != null || it.waiting) }.takeIf { inCard != null }
    val carded = cards.mapTo(HashSet()) { it.ask.id }
    val (rows, asks) = remember(store.items, carded, session.isAgent) { oneRowEach(store.items, carded, session.isAgent) }
    // A program on its way. Not beside a card, which says already what it waits for.
    val starting = model.startingName(store.ref)
    var late by remember { mutableStateOf(false) }
    // Send and the commands are off only while a program that was started isn't in front yet, and
    // only for a while, as it may never say that it has come. Once it is there, the computer keeps a
    // message until the program can take it.
    var waited by remember { mutableStateOf(false) }
    LaunchedEffect(starting != null) {
        late = false
        waited = false
        if (starting != null) {
            delay(5_000)
            late = true
            delay(5_000)
            waited = true
        }
    }
    val coming = model.wayIn(store.ref).takeIf { starting != null }
    val held = coming != null && !waited
    val announced = starting?.takeIf { cards.isEmpty() }
    // An agent says it works, unless something waits or a card still says "Allowed": never both.
    val waiting = cards.count { it.ask.page == null }
    val since = (session.state as? SessionState.Working)?.since?.takeIf { session.isAgent && waiting == 0 }
    // What runs in a shell, since then.
    val runs = (session.state as? SessionState.Working)?.since?.toLong()?.takeIf { shell }
    // Newest first, so that the end stays put when the keyboard or a card takes room.
    val entries = remember(rows, store.sending, past) { withSending(rows, store.sending - setOfNotNull(past)).asReversed() }
    val folders = remember(store.items) {
        // For each command, the folder the one before it ran in.
        var last: String? = null
        store.items.associate { item ->
            val before = last
            (item.what as? What.Ran)?.folder?.let { last = it }
            item.id to before
        }
    }
    fun follow() {
        following = true
        tapped = null
    }
    // Where the new rows start, and whether that is further up than the screen. A row that isn't drawn,
    // such as one that a card shows, leaves it to the next.
    val newSince = store.newSince
    val firstNew = remember(rows, newSince) {
        newSince?.let { rows.getOrNull(rows.at(it.place)) }?.id
    }
    var newAbove by remember(newSince) { mutableStateOf(false) }
    // The commands fold away with the scrolling, and are gone at once with a jump.
    var folds by remember { mutableStateOf(true) }
    var foldable by remember { mutableIntStateOf(0) }
    // From there on the button leads to the end, also where that is near.
    var jumped by remember { mutableStateOf(false) }
    // A screen reader goes along with it, or it would stay on the button and not say where the page is now.
    val newLine = remember(newSince) { FocusRequester() }
    var spoken by remember(newSince) { mutableStateOf(false) }
    val typing = WindowInsets.isImeVisible
    val window = LocalWindowInfo.current
    LaunchedEffect(newSince, firstNew) {
        if (newSince == null || firstNew == null || newSince.seen) return@LaunchedEffect
        // Once it is laid out.
        repeat(2) { withFrameNanos {} }
        snapshotFlow { list.shows(firstNew) to window.isWindowFocused }.collectLatest { (shown, inFront) ->
            newAbove = !shown
            // What flies past isn't seen, nor what is behind something else.
            if (shown && inFront) {
                delay(500)
                newSince.seen = true
            }
        }
    }
    val today = rememberToday()
    fun atEnd() = list.firstVisibleItemIndex == 0 && list.firstVisibleItemScrollOffset <= (tapped?.end ?: 79)
    LaunchedEffect(list) {
        snapshotFlow { list.isScrollInProgress to atEnd() }.collect { (scrolling, atEnd) ->
            if (scrolling) {
                following = atEnd
                tapped = null
            } else if (atEnd && tapped == null && !jumped) following = true
        }
    }
    // A finger that moves the conversation puts the keyboard away. What was typed stays in the field.
    val keyboard = LocalSoftwareKeyboardController.current
    LaunchedEffect(list) {
        list.interactionSource.interactions.collect { if (it is DragInteraction.Start) keyboard?.hide() }
    }
    fun goToNew() {
        val row = entries.indexOfFirst { it.key == firstNew }
        if (firstNew == null || row < 0) return
        scope.launch {
            jumped = true
            // All of it in one frame: the page grows by the commands, and the line is at its new upper end.
            list.scrollToTopOf(row + listOfNotNull(announced, since).size, firstNew, grows = if (typing) 0 else foldable)
            newSince?.seen = true
            store.readsOn()
            folds = false
            following = false
            tapped = null
            spoken = context.getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled
            repeat(2) { withFrameNanos {} }
            folds = true
            if (spoken && list.shows(firstNew)) newLine.requestFocus()
        }
    }
    // What was tapped opens below itself, so the end may go out of view.
    fun unfolds(row: String, goesOn: Boolean) {
        val end = if (following) list.firstVisibleItemScrollOffset else tapped?.end ?: 0
        tapped = Tapped(row, end, goesOn, commands = following || tapped?.commands == true, at = SystemClock.uptimeMillis())
        following = false
    }
    // Far enough up that the end is out of sight and there is something to go back to.
    val far = with(LocalDensity.current) { 120.dp.toPx() }
    val farUp by remember {
        derivedStateOf { list.firstVisibleItemIndex > 0 || list.firstVisibleItemScrollOffset > far }
    }
    var seenChange by remember { mutableIntStateOf(store.changes) }
    // What failed and is sent again goes to the end, and there are no more of them than before.
    val saying = store.sending.size + store.sending.count { it.after == null }
    var sent by remember { mutableIntStateOf(saying) }
    LaunchedEffect(store.changes) {
        if (!following && store.changes != seenChange) unread = true
        seenChange = store.changes
    }
    LaunchedEffect(following) {
        if (following) {
            unread = false
            jumped = false
        }
    }
    // What the person just sent is always brought into view.
    LaunchedEffect(saying) {
        if (saying > sent) {
            follow()
            list.scrollToItem(0)
        }
        sent = saying
    }
    LaunchedEffect(toEnd) {
        if (toEnd > 0) {
            follow()
            list.scrollToItem(0)
        }
    }
    // Asked for before the list is measured, so that a new line is never shown a frame late.
    DisposableEffect(store.changes, saying, announced != null, since != null) {
        // A row was opened or closed and the end is in view: what is new is followed on, but not in the
        // middle of the movement.
        tapped?.let { if (!list.isScrollInProgress && atEnd() && SystemClock.uptimeMillis() - it.at > OPENING) follow() }
        if (following && !list.isScrollInProgress) list.requestScrollToItem(0)
        onDispose {}
    }
    val nearTop by remember {
        derivedStateOf {
            val last = list.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            last >= list.layoutInfo.totalItemsCount - AHEAD
        }
    }
    val reachable = model.card(store.ref.machine)?.link == MachineLink.Connected
    LaunchedEffect(nearTop, store.older, store.items.size, reachable) {
        // Again when it was lost on the way: nothing here would change by that.
        while (nearTop && store.older && reachable) {
            store.loadOlder()
            delay(5_000)
        }
    }
    LaunchedEffect(store.changes) { store.seen() }
    // Who only passes by, or has something else over the page, doesn't read it.
    val lifecycle = LocalLifecycleOwner.current
    LaunchedEffect(store, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            try {
                snapshotFlow { following && window.isWindowFocused }.collectLatest { reads ->
                    if (reads) delay(1_000)
                    store.reads(reads)
                }
            } finally {
                store.reads(false)
            }
        }
    }
    SideEffect { store.atEnd = following }

    // Nothing yet: the Start buttons take the conversation's place.
    val empty = store.loaded && rows.isEmpty() && cards.isEmpty() && store.sending.isEmpty() &&
        starting == null && since == null

    // Who writes in a card has the room of what stands below it.
    var inField by remember(cards.firstOrNull()?.id) { mutableStateOf(false) }
    val writes = inField && WindowInsets.isImeVisible
    StaysClosed()
    // Also while the bar has given its room to a card.
    DraftIsFor(store, ready = !held, coming)

    Column(modifier) {
        Column(Modifier.weight(1f).fillMaxWidth()) {
            // What runs on under a card fades out above it. The button to the end does not.
            Box(Modifier.weight(1f).fillMaxWidth()) {
                Box(Modifier.fillMaxSize().fadeBottom(cards.isNotEmpty())) {
                    if (empty) {
                        Empty(session, commands)
                    } else {
                        LazyColumn(
                            Modifier.fillMaxSize().testTag("conversation"),
                            state = list,
                            reverseLayout = true,
                            // One rhythm within a turn; more air only before what the person says.
                            verticalArrangement = Arrangement.spacedBy(Space.xs, Alignment.Top),
                            // Room for the fade, so that the newest line is never in it.
                            contentPadding = PaddingValues(top = Space.s, bottom = if (cards.isEmpty()) Space.s else Space.l),
                        ) {
                            announced?.let { name ->
                                item("line-starting") { StartingLine(name, late) { model.wantTerminal = store.ref } }
                            }
                            since?.let { item("line-working") { WorkingLine(Words.name(res, session), it) } }
                            items(entries, key = { it.key }, contentType = { (it as? Entry.Of)?.item?.what?.let { what -> what::class } }) { entry ->
                                when (entry) {
                                    is Entry.Own -> SendingView(store, entry.sending)
                                    is Entry.Of -> {
                                        val item = entry.item
                                        val written = item.what is What.Wrote
                                        val steady = Modifier.steady(
                                            list, item.id, following, written, newest = entry === entries.first(),
                                            goesOn = { tapped?.goesOn == true },
                                        ) { tapped?.row }
                                        val time = store.times.above(rows, rows.at(item.place), store.older, runs)
                                        Column {
                                            if (newSince != null && item.id == firstNew) {
                                                MomentLine(
                                                    newSince.since, today, new = true,
                                                    if (spoken) Modifier.focusRequester(newLine).focusable() else Modifier,
                                                )
                                            } else if (time != null) {
                                                MomentLine(time, today, new = false)
                                            }
                                            Box(steady) {
                                                CompositionLocalProvider(LocalUnfolds provides remember(item.id) { { goesOn -> unfolds(item.id, goesOn) } }) {
                                                    ItemView(model, store, item, shell, home, folders[item.id], asks[item.id])
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if (store.older) {
                                item("older") {
                                    Text(
                                        stringResource(R.string.earlier), Modifier.fillMaxWidth(), style = Type.caption,
                                        color = kala.inkThird, textAlign = TextAlign.Center,
                                    )
                                }
                            }
                        }
                    }
                }
                val way = when {
                    empty -> null
                    following -> Way.Stopped.takeIf { newAbove && firstNew != null && newSince?.seen == false }
                    unread -> Way.New
                    farUp || jumped -> Way.End
                    else -> null
                }
                ToEnd(way, Modifier.align(Alignment.BottomEnd)) {
                    if (way == Way.Stopped) goToNew()
                    else scope.launch {
                        if (reduced) list.scrollToItem(0) else list.animateScrollToItem(0)
                        follow()
                    }
                }
            }
            // A card taller than the room scrolls, so that the field below keeps its place. A new
            // question of a screen starts at its top again. A moved cursor keeps the place.
            val asked = (cards.firstOrNull()?.ask?.what as? AskWhat.InTerminal)?.let { it.text to it.keys }
            val down = key(inCard, asked) { rememberScrollState() }
            val end = rememberScrollState()
            // Questions and a page scroll inside, above their buttons, and leave a message that failed its place.
            val inside = cards.firstOrNull()?.ask?.let { it.page != null || it.what is AskWhat.Question } == true
            LaunchedEffect(past?.id, past?.failed) {
                if (past == null) return@LaunchedEffect
                // Once it is laid out, and there is an end to go to.
                withFrameNanos {}
                val to = if (inside) end else down
                if (reduced) to.scrollTo(to.maxValue) else to.animateScrollTo(to.maxValue)
            }
            Column((if (inside) Modifier else Modifier.verticalScroll(down)).onFocusChanged { inField = it.hasFocus }) {
                cards.firstOrNull()?.let {
                    val room = if (inside) Modifier.weight(1f, fill = false) else Modifier
                    AskCard(model, it, waiting, room.padding(bottom = Space.xs))
                }
                past?.let {
                    // On a phone held sideways the card needs the room: there its last lines, with why it failed.
                    val most = if (cramped()) 64.dp else 160.dp
                    Column(if (inside) Modifier.heightIn(max = most).verticalScroll(end) else Modifier) { SendingView(store, it) }
                }
            }
        }
        ProblemLine(model)
        // The row folds away while reading back, and comes back at the end. Before what is starting can
        // take a command, it isn't there either.
        val commanding = !held && !writes && (following || tapped?.commands == true || typing) && !cramped()
        if (commanding || folds) AnimatedVisibility(
            commanding, Modifier.onSizeChanged { foldable = it.height },
            enter = expandVertically() + fadeIn(),
            exit = shrinkVertically() + fadeOut(),
        ) {
            CommandRow(commands, session.working && waiting == 0, shell && empty, openPalette)
        }
        // Nothing typed here would reach a computer that has removed this phone.
        if (model.card(store.ref.machine)?.link == MachineLink.Removed) {
            Unsent(store.draft)
        } else {
            val question = session.password
            if (question != null) {
                PasswordBar(model, store.ref, question)
            } else if (!writes) {
                Composer(
                    store,
                    placeholder = when {
                        // While a command runs, what is typed goes to it.
                        shell && session.working -> stringResource(R.string.type_into, Words.name(res, session))
                        shell -> stringResource(R.string.type_command)
                        session.isAgent -> stringResource(R.string.message_to, session.title)
                        else -> stringResource(R.string.type_here)
                    },
                    mono = shell,
                    problem = { model.problem = it },
                    working = session.working && session.isAgent,
                    canQueue = session.canQueue,
                    ready = !held,
                )
            }
        }
    }
}

/** Where in these rows, the oldest first, the one with this [place] is, or the next after it. */
private fun List<Item>.at(place: ULong) = binarySearchBy(place) { it.place }.let { if (it < 0) -it - 1 else it }

/** The height of the view's upper end over its lower one, where the first row of a list from its end starts. */
private val LazyListLayoutInfo.top get() = viewportEndOffset - afterContentPadding

/** Whether the upper end of this [row] is in view. */
private fun LazyListState.shows(row: String): Boolean = with(layoutInfo) {
    visibleItemsInfo.any { it.key == row && it.offset + it.size in 1..top }
}

/** Goes to a row at once and puts its upper end at that of the view, which [grows] by so much next. */
private suspend fun LazyListState.scrollToTopOf(row: Int, key: String, grows: Int) {
    scrollToItem(row)
    val at = layoutInfo.visibleItemsInfo.firstOrNull { it.key == key } ?: return
    scrollBy((at.offset + at.size - layoutInfo.top - grows).toFloat())
}

/** A [row] that was tapped at the time [at], with the list this far from its [end], and the [commands] in view. */
private class Tapped(val row: String, val end: Int, val goesOn: Boolean, val commands: Boolean, val at: Long)

/** As long as a row takes to open, and some more. */
private const val OPENING = 600L

/** Earlier rows are asked for this many before the first one, so that reading back doesn't stop for them. */
private const val AHEAD = 30

/** Nothing yet: an empty shell offers to start things, two in a row. */
@Composable
private fun Empty(session: Session, commands: Commands) {
    val starts = commands.starts
    val tap = rememberTap(commands)
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.BottomCenter) {
        Column(
            Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(Space.page),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            // With buttons that start something, the field's own words are enough for a shell.
            val words = when {
                session.isAgent -> stringResource(R.string.say_what_to_do, Words.name(LocalContext.current.resources, session))
                session.kind != SessionKind.SHELL || starts.isEmpty() -> stringResource(R.string.type_command_below)
                else -> null
            }
            words?.let {
                Text(
                    it, style = Type.secondary, color = kala.inkThird, textAlign = TextAlign.Center,
                    modifier = Modifier.padding(bottom = Space.m),
                )
            }
            if (session.kind == SessionKind.SHELL) {
                Column(Modifier.widthIn(max = 520.dp), verticalArrangement = Arrangement.spacedBy(Space.xs)) {
                    for (pair in starts.chunked(2)) {
                        Row(horizontalArrangement = Arrangement.spacedBy(Space.xs)) {
                            for (command in pair) {
                                KalaButton(
                                    if (command.alias && commands.startsAgent(command.id))
                                        stringResource(R.string.start_named, command.name) else command.name,
                                    { tap(command, null) },
                                    Modifier.weight(1f).heightIn(min = 52.dp).testTag("start-${command.id}"),
                                    kind = ButtonKind.Quiet, height = 52.dp, style = Type.secondaryStrong,
                                    enabled = commands.free, busy = commands.sending == command.id,
                                    note = command.hint.takeIf { command.alias },
                                    after = Icons.Rounded.KeyboardArrowDown.takeIf { command.does is Does.Pick },
                                )
                            }
                            if (pair.size == 1) Spacer(Modifier.weight(1f))
                        }
                    }
                }
            }
        }
    }
}
