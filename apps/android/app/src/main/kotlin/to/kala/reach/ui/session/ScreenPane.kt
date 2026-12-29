// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A full-screen program such as nano: its screen as text, its own commands as buttons, arrows, and
// the bar to type into it. A tap moves the cursor there.

package to.kala.reach.ui.session

import android.icu.lang.UCharacter
import android.icu.lang.UProperty
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.drag
import androidx.compose.foundation.gestures.waitForUpOrCancellation
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import kotlin.math.abs
import to.kala.reach.R
import to.kala.reach.design.Chip
import to.kala.reach.design.IconAction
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
import uniffi.kr_wire.ScreenText
import uniffi.kr_wire.Session

@Composable
fun ScreenPane(model: AppModel, store: ConversationStore, session: Session, commands: Commands, modifier: Modifier) {
    val p = kala
    val screen = store.screen
    val front = session.front
    fun press(key: String) = model.core.press(store.ref.machine, store.ref.session, front, listOf(key))
    Column(modifier) {
        Column(Modifier.weight(1f).fillMaxWidth()) {
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                if (screen != null) {
                    Rows(model, store, front, screen)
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
            val cards = model.cards(store.ref).filterNot { it.ask.what.isOnScreen }
            cards.firstOrNull()?.let {
                AskCard(model, it, cards.size, Modifier.verticalScroll(key(it.id) { rememberScrollState() }).padding(bottom = Space.xs))
            }
        }
        ProblemLine(model)
        if (!cramped()) {
            Row(
                Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = Space.xs),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                val tap = rememberTap(commands)
                for (entry in commands.shown) {
                    Chip(
                        entry.command.name, { tap(entry.command, null) {} }, Modifier.testTag("command-${entry.command.id}"),
                        enabled = commands.sending == null, busy = commands.sending == entry.command.id,
                    )
                }
            }
        }
        // The words go under the arrows where there is no room beside them.
        FlowRow(Modifier.fillMaxWidth().padding(horizontal = Space.xs), horizontalArrangement = Arrangement.SpaceBetween) {
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                IconAction(Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.left), { press("left") }, ground = p.fill)
                IconAction(Icons.Rounded.ArrowUpward, stringResource(R.string.up), { press("up") }, ground = p.fill)
                IconAction(Icons.Rounded.ArrowDownward, stringResource(R.string.down), { press("down") }, ground = p.fill)
                IconAction(Icons.AutoMirrored.Rounded.ArrowForward, stringResource(R.string.right), { press("right") }, ground = p.fill)
            }
            // A Mac's nano is pico, which can't move by words.
            if (commands.entries.any { it.command.id == "nano/word-left" }) {
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    Chip(stringResource(R.string.previous_word), { press("ctrl+left") })
                    Chip(stringResource(R.string.next_word), { press("ctrl+right") })
                }
            }
        }
        val name = screen?.title?.takeIf { it.isNotBlank() } ?: Words.name(LocalContext.current.resources, session)
        // Nothing typed here would reach a computer that has removed this phone.
        if (model.card(store.ref.machine)?.link != MachineLink.Removed) {
            Composer(store, stringResource(R.string.type_into, name), mono = true, working = false, canQueue = false)
        }
    }
}

/**
 * The program's lines with their numbers; the cursor's line is tinted and the cursor shown. A tap
 * puts the cursor there, a long press picks it up to be dragged, and pulling past either end
 * scrolls the program.
 */
@Composable
private fun Rows(model: AppModel, store: ConversationStore, front: ULong, screen: ScreenText) {
    val p = kala
    val haptic = LocalHapticFeedback.current
    val density = LocalDensity.current
    val last = screen.rows.indexOfLast { it.isNotBlank() }.coerceAtLeast(screen.cursor?.row?.toInt() ?: 0)
    val lines = remember { Lines() }
    lines.count = screen.rows.take(last + 1).size
    var height by remember { mutableIntStateOf(0) }
    val past = remember(front) {
        PastEnd(with(density) { 44.dp.toPx() }) { direction ->
            val half = (height / with(density) { 20.dp.toPx() } / 2).toInt().coerceAtLeast(1)
            model.core.scroll(store.ref.machine, store.ref.session, front, direction * half)
        }
    }
    fun move(cell: Pair<Int, Int>) =
        model.core.moveCursor(store.ref.machine, store.ref.session, front, cell.first.toUInt(), cell.second.toUInt())

    Column(
        Modifier
            .fillMaxSize()
            .onSizeChanged { height = it.height }
            .nestedScroll(past)
            .verticalScroll(rememberScrollState())
            .onPlaced { lines.all = it }
            .pointerInput(front) {
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    var taken = false
                    val up = withTimeoutOrNull(viewConfiguration.longPressTimeoutMillis) {
                        waitForUpOrCancellation().also { taken = it == null }
                    }
                    if (up != null) {
                        lines.cell(up.position)?.let(::move)
                    } else if (!taken) {
                        haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                        var sent = lines.cell(down.position)?.also(::move)
                        var sentAt = 0L
                        var wanted = sent
                        drag(down.id) { change ->
                            change.consume()
                            wanted = lines.cell(change.position) ?: wanted
                            // Not faster than the program draws: each move starts from where the cursor is.
                            if (wanted != sent && change.uptimeMillis - sentAt >= 120) {
                                sent = wanted?.also(::move)
                                sentAt = change.uptimeMillis
                            }
                        }
                        if (wanted != sent) wanted?.let(::move)
                    }
                }
            }
            .padding(vertical = Space.xs),
    ) {
        screen.rows.take(last + 1).forEachIndexed { row, raw ->
            val cursor = screen.cursor?.takeIf { it.row.toInt() == row }
            Row(Modifier.fillMaxWidth().background(if (cursor != null) p.sageTint else p.ground)) {
                Text(
                    "${row + 1}", Modifier.widthIn(min = 40.dp).padding(end = 8.dp), style = Type.monoSmall,
                    color = p.inkSecond, textAlign = TextAlign.End,
                )
                val styled = ansi(raw, p.dark, p.ink, p.ground)
                val text = if (cursor == null) styled else buildAnnotatedString {
                    val at = offsetOf(styled.text, cursor.col.toInt())
                    append(styled)
                    while (length < at + 1) append(' ')
                    val end = at + Character.charCount(Character.codePointAt(toAnnotatedString(), at))
                    addStyle(androidx.compose.ui.text.SpanStyle(background = p.sageText, color = p.ground), at, end)
                }
                Text(
                    text,
                    Modifier.weight(1f).heightIn(min = 20.dp).onPlaced { lines.places[row] = it },
                    style = Type.mono, onTextLayout = { lines.layouts[row] = it },
                )
            }
        }
    }
}

/** Where each line was drawn, to tell which row and column a finger is on. */
private class Lines {
    var all: LayoutCoordinates? = null
    var count = 0
    val places = HashMap<Int, LayoutCoordinates>()
    val layouts = HashMap<Int, TextLayoutResult>()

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
private class PastEnd(private val enough: Float, private val scroll: (Int) -> Unit) : NestedScrollConnection {
    private var beyond = 0f

    override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
        if (source == NestedScrollSource.UserInput) beyond += available.y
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
