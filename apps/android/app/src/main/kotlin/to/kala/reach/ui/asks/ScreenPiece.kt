// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Something in a program's terminal that waits for a key and that only the screen explains: that piece
// of the screen as it is, and the keys to press on it, or a button for each choice of its numbered menu.

package to.kala.reach.ui.asks

import to.kala.reach.design.fadeBottom
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.State
import to.kala.reach.design.fadeTop
import kotlinx.coroutines.flow.first
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.pressable
import to.kala.reach.model.AppModel
import to.kala.reach.model.OpenAsk
import to.kala.reach.ui.session.addresses
import to.kala.reach.ui.session.openLink
import uniffi.kr_core.MenuChoice
import uniffi.kr_core.menuChoices
import uniffi.kr_wire.AskWhat

/** The arrows, which stay together. The keys that answer come before them, those that end after. */
private val ARROWS = listOf(
    Triple("up", Icons.Rounded.ArrowUpward, R.string.up),
    Triple("down", Icons.Rounded.ArrowDownward, R.string.down),
    Triple("left", Icons.AutoMirrored.Rounded.ArrowBack, R.string.left),
    Triple("right", Icons.AutoMirrored.Rounded.ArrowForward, R.string.right),
)
private val ENDS = mapOf("tab" to "Tab", "space" to "Space", "esc" to "Esc", "ctrl+c" to "Stop", "enter" to "Enter")

/** What the headline says for a numbered menu with words of its own, or null. */
internal fun menuHeadline(what: AskWhat): String? = (what as? AskWhat.InTerminal)
    ?.takeIf { it.text.isNotBlank() && menuChoices(it.rows, it.keys).isNotEmpty() }?.text

private val RULE = "─━═╌╭╮╰╯┌┐└┘├┤▔▁ -".toSet()

/** The lines that frames are drawn with. A diff's "-" is not one of them. */
private val FRAME = RULE - ' ' - '-'
private const val SIDES = "│┃║"

/** Keys that move about or back out. Every other key may say yes to what is on the screen. */
private val MOVES = setOf("up", "down", "left", "right", "tab", "esc")

/**
 * The screen without the frames drawn around it. Its rows break where the card ends, so that nothing
 * of them is off to the side, and a frame would break with them.
 */
private fun unframed(rows: List<String>): List<String> = rows
    .filterNot { row -> row.any { it in FRAME } && row.all { it in FRAME || it in SIDES || it == ' ' } }
    .map { row ->
        val first = row.indexOfFirst { it != ' ' }
        val inside = if (first >= 0 && row[first] in SIDES) row.replaceRange(first, first + 1, " ") else row
        inside.trimEnd { it == ' ' || it in SIDES }
    }

/**
 * What stands above the menu, as words: the frames and rules drawn around them say nothing, and
 * [headline] has been said. Every row with words stays. Where a dialog begins is not for the phone
 * to guess: a cut could lose its title, or the price of what Enter buys.
 */
private fun wordsAbove(rows: List<String>, headline: String): String {
    // Any blank counts, as the core that made the buttons counts them.
    fun blank(c: Char) = c.isWhitespace() || Character.isSpaceChar(c)
    val menu = rows.indexOfLast { row ->
        val words = row.trimStart { blank(it) || it in "│┃║❯›▶" }
        words.length > 2 && words[0] == '1' && words[1] in ".)" && blank(words[2])
    }
    val lines = mutableListOf<String>()
    for (row in if (menu < 0) rows else rows.take(menu)) {
        val line = row.trim { it in " │┃║" }
        // One blank row stands for a run of them, and none leads.
        if (line.isNotEmpty() && line.all { it in RULE } || line.isEmpty() && lines.lastOrNull().isNullOrEmpty()) continue
        if (lines.isEmpty() && line == headline) continue
        lines += line
    }
    return lines.joinToString("\n").trimEnd()
}

/** The marks that menus without numbers put before the choice that Enter takes. */
private const val CURSORS = "❯›▶"

/**
 * A scroll through the question that reaches an end stops there: it must not pull the card away. A
 * drag on rows that don't move is the card's.
 */
internal class Stays : NestedScrollConnection {
    private var moved = false

    override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
        if (consumed.y != 0f) moved = true
        return if (moved) available else Offset.Zero
    }

    override suspend fun onPostFling(consumed: Velocity, available: Velocity): Velocity {
        val kept = if (moved || consumed.y != 0f) available else Velocity.Zero
        moved = false
        return kept
    }
}

/** What stands above the choices or the keys, and how far it was read. */
private class Reading(
    val scroll: ScrollState,
    /** Its start and its end were in view. */
    val whole: Boolean,
    above: State<Boolean>,
    /** Where the row with the cursor stands, once it was laid out. */
    val cursor: MutableState<Int?>,
) {
    /** More stands above what is in view. */
    val more by above
    val long get() = scroll.maxValue in 1 until Int.MAX_VALUE
}

@Composable
private fun reading(words: String): Reading {
    // Read at one width and text size is not read at another.
    val shape = LocalConfiguration.current.let { it.screenWidthDp to it.fontScale }
    val scroll = remember(words, shape) { ScrollState(0) }
    var top by remember(words, shape) { mutableStateOf(words.isEmpty()) }
    var bottom by remember(words, shape) { mutableStateOf(words.isEmpty()) }
    val cursor = remember(scroll) { mutableStateOf<Int?>(null) }
    LaunchedEffect(scroll) {
        if (words.isEmpty()) return@LaunchedEffect
        // It opens at the end, which is what stands next to the choices. A menu that would be out of
        // sight there opens with its cursor in the upper part instead.
        snapshotFlow { scroll.maxValue }.first { it != Int.MAX_VALUE }
        val at = cursor.value
        scroll.scrollTo(if (at != null && at < scroll.maxValue) (at - scroll.viewportSize / 3).coerceAtLeast(0) else scroll.maxValue)
        // Words that don't fit are read once both their start and their end were in view.
        snapshotFlow { scroll.value }.first {
            if (it == 0) top = true
            if (it >= scroll.maxValue) bottom = true
            top && bottom
        }
    }
    return Reading(scroll, top && bottom, remember(scroll) { derivedStateOf { scroll.value > 0 } }, cursor)
}

@Composable
fun ScreenPiece(model: AppModel, open: OpenAsk, what: AskWhat.InTerminal, compact: Boolean) {
    val press = model.keys[open.id]
    val sending = press != null && press.refused == null
    // A new picture has to rest like a new card: the tap may have been meant for the one before.
    val still = remember(open.id, what.seen, what.keys) { Still() }
    val down = rememberScrollState()
    val stays = remember { Stays() }
    // The keys can change on the same picture: kr takes the yes away and leaves only Esc.
    val choices = remember(what.rows, what.keys) { menuChoices(what.rows, what.keys) }
    // With a numbered menu, the screen and the other keys wait until somebody wants them.
    var more by remember(open.id) { mutableStateOf(false) }
    val numbered = choices.isNotEmpty()
    val words = remember(what.rows, what.text, numbered) { if (numbered) wordsAbove(what.rows, what.text) else "" }
    val shown = remember(what.rows) { unframed(what.rows) }
    // The words above a numbered menu have to be read before a choice is taken. Without one the line that
    // asks stands right above the keys, and what comes before it is there for who wants it.
    val read = reading(if (numbered) words else shown.joinToString("\n"))
    val cursor = if (numbered) null else shown.indexOfLast { it.trimStart().firstOrNull()?.let(CURSORS::contains) == true }.takeIf { it >= 0 }
    // The sheet lies over every screen, so it goes out of the way of a page that a link opens.
    val follow = { url: String ->
        if (!compact) model.behindPage(open.id)
        openLink(model, open.ref, url)
    }
    // A code and the address to type it at are seen together.
    val signsIn = what.rows.any { oneTimeCode(it) != null }
    // What waits is at the bottom.
    LaunchedEffect(what.seen, down.maxValue) { down.scrollTo(down.maxValue) }
    Column(Modifier.fillMaxWidth()) {
        // The words of a numbered menu are the headline above this.
        if (!numbered && what.text.isNotEmpty()) {
            Text(what.text, Modifier.padding(top = Space.xxs), style = Type.bodyStrong)
        }
        val screen = @Composable {
            // With large text the line that asks takes more room, and it is what must not be cut.
            val room = (if (signsIn) 320.dp else if (compact) 176.dp else 240.dp) * LocalDensity.current.fontScale.coerceAtLeast(1f)
            CodeBlock(Modifier.padding(top = Space.xs).fillMaxWidth().heightIn(max = room), scroll = false) {
                ScreenRows(
                    shown, Type.monoSmall, kala.blockDim, follow,
                    if (numbered) Modifier.nestedScroll(stays).verticalScroll(down) else {
                        Modifier.fadeTop(read.more).fadeBottom(read.scroll.canScrollForward)
                            .nestedScroll(stays).verticalScroll(read.scroll).testTag("ask-rows")
                    },
                    mark = cursor, onMark = { read.cursor.value = it },
                )
            }
        }
        if (!numbered) screen()
        if (words.isNotEmpty()) {
            ScreenRows(
                words.lines(), Type.secondary, kala.inkSecond, follow,
                Modifier.padding(top = Space.xs).heightIn(max = 200.dp).fadeTop(read.more)
                    .fadeBottom(read.scroll.canScrollForward).nestedScroll(stays).verticalScroll(read.scroll)
                    .testTag("ask-rows"),
                color = kala.inkSecond,
            )
        }
        val free = read.whole || !numbered
        if (!free && read.long) {
            Text(
                stringResource(R.string.scroll_up_first), Modifier.padding(top = Space.xs).testTag("ask-cut"),
                style = Type.footnoteStrong, color = kala.amberText,
            )
        }
        // Made anew for a new picture: a finger that is already down on a button presses nothing.
        key(what.seen, what.keys, what.rows) {
            Column(Modifier.fillMaxWidth().padding(top = Space.xs).watched(still), Arrangement.spacedBy(Space.xs)) {
                val press = { key: String -> if (still.counts()) model.press(open, key, what.seen) }
                for (choice in choices) Choice(choice, !sending && free, follow) { press(choice.key) }
                if (numbered && !more) {
                    TextAction(stringResource(R.string.more), { more = true }, Modifier.testTag("more-keys"), color = kala.inkSecond)
                } else {
                    if (numbered) screen()
                    Keys(what.keys.filter { key -> choices.none { it.key == key } }, numbered, sending, free, press)
                }
            }
        }
        press?.refused?.let {
            Text(it, Modifier.padding(top = Space.xs), style = Type.footnote, color = kala.danger)
        }
        // The sheet has this at its foot.
        if (compact && (!numbered || more)) {
            TextAction(
                stringResource(R.string.open_terminal), { model.openTerminal(open) },
                Modifier.align(Alignment.End),
            )
        }
    }
}

/** The keys that are not choices of a menu. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Keys(
    keys: List<String>,
    underMenu: Boolean,
    sending: Boolean,
    read: Boolean,
    press: (String) -> Unit,
) {
    FlowRow(
        horizontalArrangement = Arrangement.spacedBy(Space.xs),
        verticalArrangement = Arrangement.spacedBy(Space.xs),
    ) {
        @Composable
        fun Key(key: String, label: String) = KalaButton(
            label,
            { press(key) },
            Modifier.widthIn(min = 48.dp),
            // Under a menu's choices none stands out.
            kind = if (key == "enter" && !underMenu) ButtonKind.Primary else ButtonKind.Quiet,
            height = 48.dp,
            // Under a menu, Enter and Space take the choice that is marked, and a digit or a letter is an
            // answer: they wait as the choices do.
            enabled = !sending && (read || key in MOVES),
        )
        for (key in keys.filter { key -> key !in ENDS && ARROWS.none { it.first == key } }) Key(key, key)
        val arrows = ARROWS.filter { it.first in keys }
        if (arrows.isNotEmpty()) {
            Row(horizontalArrangement = Arrangement.spacedBy(Space.xxs)) {
                for ((key, icon, name) in arrows) {
                    IconAction(
                        icon, stringResource(name), { press(key) },
                        ground = kala.fillStrong, tint = if (sending) kala.inkThird else kala.ink,
                        enabled = !sending,
                    )
                }
            }
        }
        for ((key, label) in ENDS) if (key in keys) Key(key, label)
    }
}

/** A choice of the menu, by its words; it presses the digit that stands before it on the screen. */
@Composable
private fun Choice(choice: MenuChoice, enabled: Boolean, follow: (String) -> Unit, choose: () -> Unit) {
    // An address or a code said about a choice stands beside its button: a tap on it answers nothing.
    // One in the choice's own words stands above it, and the button says only what it does.
    val apart = addresses(choice.detail).isNotEmpty() || oneTimeCode(choice.detail) != null
    val aside = addresses(choice.label).isNotEmpty() || oneTimeCode(choice.label) != null
    if (aside) {
        ScreenRows(
            listOf(choice.label), Type.secondaryStrong, kala.ink, follow,
            Modifier.padding(horizontal = Space.s), color = kala.ink,
        )
    }
    Column(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(Radius.small))
            .background(kala.fillStrong)
            .pressable(choose, enabled = enabled)
            .heightIn(min = 48.dp)
            .padding(horizontal = Space.s, vertical = Space.xs),
        Arrangement.Center,
    ) {
        val says = if (aside) stringResource(R.string.choose_this) else choice.label
        Text(says, style = Type.secondaryStrong, color = if (enabled) kala.ink else kala.inkThird)
        if (choice.detail.isNotEmpty() && !apart) Text(choice.detail, style = Type.footnote, color = kala.inkSecond)
    }
    if (apart) {
        ScreenRows(
            listOf(choice.detail), Type.footnote, kala.inkSecond, follow,
            Modifier.padding(horizontal = Space.s), color = kala.inkSecond,
        )
    }
}
