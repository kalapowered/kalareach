// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A full-screen program such as nano: its screen as text, its own commands in one row, the arrows,
// and the bar to type into it. A tap moves the cursor there, and the view follows the cursor unless
// a hand has just moved it.

package to.kala.reach.ui.session

import android.icu.lang.UCharacter
import android.icu.lang.UProperty
import android.os.SystemClock
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.gestures.waitForUpOrCancellation
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.isSpecified
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import kotlin.math.abs
import to.kala.reach.R
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.ConversationStore
import to.kala.reach.model.Words
import to.kala.reach.model.isOnScreen
import to.kala.reach.ui.cramped
import to.kala.reach.ui.ProblemLine
import to.kala.reach.ui.asks.AskCard
import uniffi.kr_core.MachineLink
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.ScreenText
import uniffi.kr_wire.Session
import androidx.compose.runtime.rememberCoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.connectbot.terminal.VTermKey
import to.kala.reach.ui.terminal.Arrow

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ScreenPane(
    model: AppModel,
    store: ConversationStore,
    session: Session,
    commands: Commands,
    openPalette: () -> Unit,
    modifier: Modifier,
) {
    val p = kala
    val screen = store.screen
    val front = session.front
    // No picture of the program, or an old one: what is typed or confirmed now would go to something
    // that nobody can see. A screen that stays empty on a computer that is reached is what it shows.
    val connected = model.card(store.ref.machine)?.link == MachineLink.Connected
    // A line of the program's own, such as "Write to File:", is a picture too.
    val empty = screen == null || screen.cursor == null && (screen.rows + screen.status).all { it.isBlank() }
    var stayedEmpty by remember(front, empty, connected) { mutableStateOf(false) }
    LaunchedEffect(front, empty, connected) {
        if (empty && connected) {
            delay(10_000)
            stayedEmpty = true
        }
    }
    val unseen = !connected || empty && !stayedEmpty
    // A file is being edited, not only shown.
    val editing = screen?.edits == true
    val hand = remember { Hand() }
    // Counts what the person did that moves the cursor, after which the view follows again.
    var acted by remember { mutableIntStateOf(0) }
    val typing = WindowInsets.isImeVisible
    // Who writes in a card has the room of what stands below it.
    val cards = model.cards(store.ref).filterNot { it.ask.what.isOnScreen }
    var inField by remember(cards.firstOrNull()?.id) { mutableStateOf(false) }
    val writes = inField && typing
    StaysClosed()
    DraftIsFor(store)
    // Only what the person does: a reply that comes later must not move the view from under them.
    var said by remember { mutableIntStateOf(store.sending.size) }
    LaunchedEffect(store.sending.size) {
        if (store.sending.size > said) hand.scrolled = 0
        said = store.sending.size
    }
    LaunchedEffect(commands.pressed) { hand.scrolled = 0 }
    LaunchedEffect(typing, acted) { hand.scrolled = 0 }
    fun press(key: String) {
        acted++
        model.core.press(store.ref.machine, store.ref.session, front, listOf(key))
    }
    Column(modifier) {
        Column(Modifier.weight(1f).fillMaxWidth()) {
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                if (screen != null) {
                    Rows(model, store, front, screen, editing, hand, acted)
                } else {
                    // Until the program's text arrives, say so and offer the terminal, which has it now.
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Text(stringResource(R.string.screen_coming), style = Type.secondary, color = p.inkThird)
                        TextAction(stringResource(R.string.open_terminal), { model.wantTerminal = store.ref })
                    }
                }
            }
            screen?.status?.takeIf { it.isNotBlank() }?.let {
                Text(
                    it, Modifier.fillMaxWidth().background(p.fill).padding(horizontal = Space.m, vertical = 4.dp),
                    style = Type.monoSmall, color = p.inkSecond, textAlign = TextAlign.Center, maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            // A card taller than the room scrolls, so that the field below keeps its place.
            cards.firstOrNull()?.let {
                // Questions scroll inside, above their button.
                val room = if (it.ask.what is AskWhat.Question) Modifier
                else Modifier.verticalScroll(key(it.id) { rememberScrollState() })
                AskCard(model, it, cards.size, room.onFocusChanged { at -> inField = at.hasFocus }.padding(bottom = Space.xs))
            }
        }
        ProblemLine(model)
        Unsent(store)
        if (writes) return@Column
        // While something is being typed on a low screen, the program's text needs the room.
        if (!cramped()) {
            // The arrows stand below it too, and with the keyboard up the program needs the room.
            val most = if (WindowInsets.isImeVisible) 1 else 2
            CommandRow(
                commands, working = false, bigStarts = false, openPalette, under = 120.dp, most = most,
                grey = { unseen && it.substringAfter('/') == "enter" },
            ) { keyElsewhere(it, editing) }
        }
        // By the program in front: a finger that rests on an arrow is for that one.
        key(front) {
            Row(
                Modifier.fillMaxWidth().background(if (p.dark) p.ground else p.fill).padding(4.dp)
                    .alpha(if (unseen) 0.4f else 1f),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                val move = { code: Int ->
                    press(when (code) { VTermKey.LEFT -> "left"; VTermKey.RIGHT -> "right"; VTermKey.UP -> "up"; else -> "down" })
                }
                val each = Modifier.weight(1f)
                Arrow("←", VTermKey.LEFT, stringResource(R.string.left), move, each, !unseen)
                Arrow("↑", VTermKey.UP, stringResource(R.string.up), move, each, !unseen)
                Arrow("↓", VTermKey.DOWN, stringResource(R.string.down), move, each, !unseen)
                Arrow("→", VTermKey.RIGHT, stringResource(R.string.right), move, each, !unseen)
            }
        }
        val name = screen?.title?.takeIf { it.isNotBlank() } ?: Words.name(LocalContext.current.resources, session)
        // Nothing typed here would reach a computer that has removed this phone.
        val question = session.password
        if (model.card(store.ref.machine)?.link == MachineLink.Removed) {
            Unsent(store.draft)
        } else {
            if (question != null) {
                PasswordBar(model, store.ref, question)
            } else {
                val words = if (unseen) stringResource(R.string.screen_waiting) else stringResource(R.string.type_into, name)
                Composer(
                    store, words, mono = true, working = false, canQueue = false, waiting = unseen,
                    problem = { model.problem = it },
                )
            }
        }
    }
}

/**
 * What was said to the program and didn't get through: the computer said no, it waits for the
 * computer, or it takes long. The conversation has these rows, and it isn't shown.
 */
@Composable
private fun Unsent(store: ConversationStore) {
    // On its way for longer than a moment.
    var late by remember { mutableStateOf(setOf<String>()) }
    val ids = store.sending.map { it.id }
    LaunchedEffect(ids) {
        delay(1_500)
        late = ids.toSet()
    }
    val rows = store.sending.filter { it.failed != null || it.waiting || it.id in late }
    if (rows.isEmpty()) return
    Column(Modifier.fillMaxWidth().heightIn(max = 180.dp).verticalScroll(rememberScrollState())) {
        rows.forEach { SendingView(store, it) }
    }
}

/** What the arrows do, and what a pull does while a file is being edited: these stay in the list of commands. */
private fun keyElsewhere(id: String, editing: Boolean): Boolean {
    val key = id.substringAfter('/')
    return key in setOf("up", "down", "left", "right") ||
        editing && key in setOf("page-up", "page-down")
}

/**
 * The program's lines; the cursor's line is tinted and the cursor shown. They have no numbers: which
 * line of a longer file the first one is, only the program knows. A tap puts the cursor there, or
 * opens the web address under the finger. A long press picks the cursor up to be dragged, and
 * pulling past either end scrolls the program. In a file that is being edited a tap on an address
 * puts the cursor there too.
 */
@Composable
private fun Rows(
    model: AppModel,
    store: ConversationStore,
    front: ULong,
    screen: ScreenText,
    editing: Boolean,
    hand: Hand,
    acted: Int,
) {
    val p = kala
    val haptic = LocalHapticFeedback.current
    val density = LocalDensity.current
    val last = screen.rows.indexOfLast { it.isNotBlank() }.coerceAtLeast(screen.cursor?.row?.toInt() ?: 0)
    val lines = remember { Lines() }
    lines.count = screen.rows.take(last + 1).size
    var height by remember { mutableIntStateOf(0) }
    var width by remember { mutableIntStateOf(0) }
    val past = remember(front) {
        PastEnd(with(density) { 44.dp.toPx() }, hand) { direction ->
            val half = (height / with(density) { 20.dp.toPx() } / 2).toInt().coerceAtLeast(1)
            model.core.scroll(store.ref.machine, store.ref.session, front, direction * half)
        }
    }
    val scope = rememberCoroutineScope()
    fun move(cell: Pair<Int, Int>) {
        hand.scrolled = 0
        model.core.moveCursor(store.ref.machine, store.ref.session, front, cell.first.toUInt(), cell.second.toUInt())
    }
    // The program draws in columns, so a line is never broken: the view moves over it.
    val vertical = rememberScrollState()
    val sideways = rememberScrollState()
    // The cursor comes into view when it moves or the room changes.
    var cursorTop by remember { mutableIntStateOf(0) }
    // When the view last moved sideways for the cursor. A hand that moves it later keeps it.
    var followed by remember(front) { mutableLongStateOf(0L) }
    LaunchedEffect(screen.cursor, height, width, acted, cursorTop) {
        // Once the lines are laid out.
        withFrameNanos {}
        if (vertical.isScrollInProgress || sideways.isScrollInProgress || hand.busy) return@LaunchedEffect
        val cursor = screen.cursor
        if (cursor == null) {
            // What the program shows without one, such as a menu, starts at the left.
            if (followed > hand.scrolled) sideways.scrollTo(0)
            followed = 0
            return@LaunchedEffect
        }
        val at = lines.letter(cursor.row.toInt(), cursor.col.toInt()) ?: return@LaunchedEffect
        // A line stays beside it, where there is room for one.
        val margin = at.height.coerceAtMost((height - at.height).coerceAtLeast(0f))
        if (at.top < vertical.value) {
            vertical.scrollTo((at.top - margin).toInt())
        } else if (at.bottom > vertical.value + height) {
            vertical.scrollTo((at.bottom + margin).toInt() - height)
        }
        if (at.left >= sideways.value && at.right <= sideways.value + width) return@LaunchedEffect
        // A few letters stay beside it, and a line shows from its start while it can.
        val beside = 4 * at.width
        sideways.scrollTo(
            when {
                at.right + beside <= width -> 0
                at.left < sideways.value -> (at.left - beside).toInt()
                else -> (at.right + beside).toInt() - width
            },
        )
        followed = SystemClock.uptimeMillis()
    }

    // A terminal's columns run from the left in every language.
    CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
        Column(
            Modifier
                .fillMaxSize()
                .onSizeChanged {
                    height = it.height
                    width = it.width
                }
                .nestedScroll(past)
                .verticalScroll(vertical)
                .horizontalScroll(sideways)
                // As wide as the longest line, and never narrower than the room.
                .widthIn(min = with(density) { width.toDp() })
                .width(IntrinsicSize.Max)
                .onPlaced { lines.all = it }
                .pointerInput(front) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        var taken = false
                        val up = withTimeoutOrNull(viewConfiguration.longPressTimeoutMillis) {
                            waitForUpOrCancellation().also { taken = it == null }
                        }
                        if (up != null) {
                            lines.cell(up.position)?.let { cell ->
                                val address = lines.address(cell)
                                if (address != null) openLink(model, store.ref, address) else move(cell)
                            }
                        } else if (!taken) {
                            hand.holds = true
                            haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                            var sent = lines.cell(down.position)?.also(::move)
                            var sentAt = down.uptimeMillis + viewConfiguration.longPressTimeoutMillis
                            var wanted = sent
                            var now = sentAt
                            // Every event is the cursor's, also a resting finger's: one left over
                            // would let the list take the gesture back.
                            while (true) {
                                val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
                                change.consume()
                                now = change.uptimeMillis
                                wanted = lines.cell(change.position) ?: wanted
                                if (!change.pressed) break
                                // Not faster than the program draws: each move starts from where the cursor is.
                                if (wanted != sent && now - sentAt >= MOVE_EVERY_MS) {
                                    sent = wanted?.also(::move)
                                    sentAt = now
                                }
                            }
                            hand.holds = false
                            val last = wanted.takeIf { it != sent }
                            if (last != null) scope.launch {
                                delay((sentAt + MOVE_EVERY_MS - now).coerceIn(0, MOVE_EVERY_MS))
                                move(last)
                            }
                        }
                    }
                }
                .padding(vertical = Space.xs),
        ) {
            // A tap in a file being edited puts the cursor there instead.
            val found = remember(screen.rows, screen.wraps, editing) {
                val plain = screen.rows.map { ansi(it, false, Color.Black, Color.White).text }
                if (editing) plain.map { emptyList() } else addresses(plain, screen.wraps.map { it.toInt() }.toSet())
            }
            screen.rows.take(last + 1).forEachIndexed { row, raw ->
                val cursor = screen.cursor?.takeIf { it.row.toInt() == row }
                val place = Modifier.onPlaced { if (cursor != null) cursorTop = it.positionInParent().y.toInt() }
                val styled = ansi(raw, p.dark, p.ink, p.ground)
                val links = found[row]
                lines.links[row] = links
                val open = stringResource(R.string.open)
                val text = buildAnnotatedString {
                    append(styled)
                    links.forEach { (at, _) ->
                        addStyle(SpanStyle(textDecoration = TextDecoration.Underline), at.first, at.last + 1)
                    }
                    if (cursor != null) {
                        val at = offsetOf(styled.text, cursor.col.toInt())
                        while (length < at + 1) append(' ')
                        val end = at + Character.charCount(Character.codePointAt(toAnnotatedString(), at))
                        addStyle(SpanStyle(background = p.sageText, color = p.ground), at, end)
                    }
                }
                Text(
                    text,
                    Modifier.fillMaxWidth().background(if (cursor != null) p.sageTint else p.ground).then(place)
                        .padding(horizontal = Space.s).heightIn(min = 20.dp).drawBehind { ground(text, lines.layouts[row]) }
                        .onPlaced { lines.places[row] = it }
                        .semantics {
                            customActions = links.map { (_, address) ->
                                CustomAccessibilityAction("$open $address") { openLink(model, store.ref, address); true }
                            }
                        },
                    style = Type.mono, softWrap = false, maxLines = 1, onTextLayout = { lines.layouts[row] = it },
                )
            }
        }
    }
}

private const val MOVE_EVERY_MS = 120L

/** A hand on the lines: the view isn't moved under it, nor just after it has moved them. */
private class Hand {
    var holds = false

    /** When a hand last scrolled, by the uptime clock. */
    var scrolled = 0L
    val busy get() = holds || SystemClock.uptimeMillis() - scrolled < 2_000
}

/**
 * The ground that the program sets, over the whole height of the row: under the letters alone it would
 * leave a line of ours between two rows.
 */
private fun DrawScope.ground(text: AnnotatedString, layout: TextLayoutResult?) {
    if (layout == null || layout.layoutInput.text != text) return
    text.spanStyles.filter { it.item.background.isSpecified }.forEach { span ->
        val from = layout.getHorizontalPosition(span.start, usePrimaryDirection = true)
        val to = layout.getHorizontalPosition(span.end, usePrimaryDirection = true)
        drawRect(span.item.background, Offset(from, 0f), Size(to - from, size.height))
    }
}

/** Where each line was drawn, to tell which row and column a finger is on. */
private class Lines {
    var all: LayoutCoordinates? = null
    var count = 0
    val places = HashMap<Int, LayoutCoordinates>()
    val layouts = HashMap<Int, TextLayoutResult>()
    val links = HashMap<Int, List<Pair<IntRange, String>>>()

    /** The web address at a row and column. */
    fun address(cell: Pair<Int, Int>): String? {
        val line = layouts[cell.first]?.layoutInput?.text?.text ?: return null
        val at = offsetOf(line, cell.second)
        return links[cell.first]?.firstOrNull { at in it.first }?.second
    }

    /** Where a column of a row is drawn, from the top left of the first row. */
    fun letter(row: Int, col: Int): Rect? {
        val column = all?.takeIf { it.isAttached } ?: return null
        val place = places[row]?.takeIf { it.isAttached } ?: return null
        val layout = layouts[row]?.takeIf { it.layoutInput.text.text.isNotEmpty() } ?: return null
        val text = layout.layoutInput.text.text
        val box = layout.getBoundingBox(offsetOf(text, col).coerceIn(0, text.length - 1))
        return box.translate(column.localPositionOf(place, Offset.Zero))
    }

    fun cell(finger: Offset): Pair<Int, Int>? {
        val column = all ?: return null
        var found: Pair<Int, Offset>? = null
        for (row in 0 until count) {
            val place = places[row]?.takeIf { it.isAttached } ?: continue
            val at = finger - column.localPositionOf(place, Offset.Zero)
            // The first line that ends below the finger, else the last.
            found = row to at
            if (at.y < place.size.height) break
        }
        val (row, at) = found ?: return null
        val layout = layouts[row] ?: return null
        return row to columnOf(layout.layoutInput.text.text, layout.getOffsetForPosition(at))
    }
}

/** Tells a pull past the top (-1) or the bottom (1) of what is shown, once for each pull. */
private class PastEnd(
    private val enough: Float,
    private val hand: Hand,
    private val scroll: (Int) -> Unit,
) : NestedScrollConnection {
    private var beyond = 0f

    override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
        if (source == NestedScrollSource.UserInput) {
            hand.scrolled = SystemClock.uptimeMillis()
            // A pull that comes back and moves the lines again is taken back.
            if (consumed.y * beyond < 0) beyond = 0f
            beyond += available.y
        }
        return Offset.Zero
    }

    override suspend fun onPreFling(available: Velocity): Velocity {
        if (abs(beyond) > enough) scroll(if (beyond > 0) -1 else 1)
        beyond = 0f
        return Velocity.Zero
    }
}

/** Where a column of the terminal is in a line's text: a wide character takes two, a mark none. */
private fun offsetOf(line: String, column: Int): Int {
    var at = 0
    var reached = 0
    while (at < line.length) {
        val point = line.codePointAt(at)
        val width = columns(point)
        if (width > 0 && reached + width > column) return at
        reached += width
        at += Character.charCount(point)
    }
    return at + (column - reached)
}

private fun columnOf(line: String, offset: Int): Int {
    var at = 0
    var reached = 0
    while (at < offset && at < line.length) {
        val point = line.codePointAt(at)
        reached += columns(point)
        at += Character.charCount(point)
    }
    return reached + (offset - at).coerceAtLeast(0)
}

private fun columns(point: Int): Int {
    val type = Character.getType(point).toByte()
    if (type == Character.NON_SPACING_MARK || type == Character.ENCLOSING_MARK || type == Character.FORMAT) return 0
    return when (UCharacter.getIntPropertyValue(point, UProperty.EAST_ASIAN_WIDTH)) {
        UCharacter.EastAsianWidth.WIDE, UCharacter.EastAsianWidth.FULLWIDTH -> 2
        else -> 1
    }
}
