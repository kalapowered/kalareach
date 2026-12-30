// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The commands above the bar, in two rows that scroll as one.

package to.kala.reach.ui.session

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Apps
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.Placeable
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.isTraversalGroup
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.traversalIndex
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.Chip
import to.kala.reach.design.IconAction
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.fadeEnd
import to.kala.reach.design.kala
import to.kala.reach.design.sign
import to.kala.reach.design.wholeIn
import to.kala.reach.design.widthOf
import uniffi.kr_wire.PaletteCommand

/**
 * Stop while something works, then the commands by use, and at the end the whole palette.
 * [bigStarts] says that the Start buttons are on screen, and [elsewhere] which commands have keys
 * of their own there; the row leaves both out. [grey] says which can't be tapped yet. [under] is how
 * much stands below, and [most] how many rows there may be.
 */
@Composable
fun CommandRow(
    commands: Commands,
    working: Boolean,
    bigStarts: Boolean,
    openAll: () -> Unit,
    under: Dp = 64.dp,
    most: Int = 2,
    grey: (String) -> Boolean = { false },
    elsewhere: (String) -> Boolean = { false },
) {
    // While something works our own Stop comes first, so the machine's is not shown twice.
    // What is on its way shows in the row, also when it was tapped in the list and doesn't live here.
    val sent = commands.sending
    val stops = working && commands.stop != null
    val chips = commands.shown.filter { it.command.id == sent || it.row && !elsewhere(it.command.id) }
        .map { it.command }
        .filter { !(bigStarts && it.starting) && !(stops && it.stops) }
    val stop = stringResource(R.string.stop)
    // Around the word: the button's own room, its sign and what it keeps clear.
    val stopWidth = widthOf(stop, Type.footnoteStrong) + with(LocalDensity.current) { 56.dp.roundToPx() }
    Row(Modifier.fillMaxWidth().padding(start = Space.xs), verticalAlignment = Alignment.CenterVertically) {
        if (stops) {
            val haptics = LocalHapticFeedback.current
            Chip(
                stop,
                {
                    haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                    commands.stop()
                },
                Modifier.padding(end = 6.dp).testTag("stop"), icon = Icons.Rounded.Stop, tinted = true,
                enabled = !commands.stopping && commands.live, busy = commands.stopping,
            )
        }
        Chips(commands, chips, sent, Modifier.weight(1f), if (stops) 0 else stopWidth, under, most, grey)
        IconAction(
            Icons.Rounded.Apps, stringResource(R.string.all_commands), openAll,
            Modifier.padding(horizontal = 4.dp).testTag("all-commands"), ground = kala.fill, size = 40.dp,
        )
    }
}

/** Whether one set of commands fits beside each other, and where each of them stands. */
private class Laid {
    var fits: Boolean? = null
    var at = emptyMap<String, IntRange>()
}

/** [spare] is kept free for a Stop that isn't there, so that its coming and going moves no command to the other row. */
@Composable
private fun Chips(
    commands: Commands, chips: List<PaletteCommand>, sent: String?, modifier: Modifier, spare: Int, under: Dp, most: Int,
    grey: (String) -> Boolean,
) {
    val tap = rememberTap(commands)
    val density = LocalDensity.current
    val across = rememberScrollState()
    var window by remember { mutableStateOf<LayoutCoordinates?>(null) }
    val rows = commands.rowOf(chips)
    val size = LocalWindowInfo.current.containerSize
    // Settled once for a set of commands and a width: a label that gets longer moves none of them.
    val laid = remember(chips.mapTo(HashSet()) { it.id }, size.width, density) { Laid() }
    // A question of the program in front has fewer commands, and must not pull its text down and up.
    val tall = remember(commands.front) { BooleanArray(1) }
    // What a second row must leave to the conversation.
    val screen = with(density) { size.height.toDp() }
    val least = if (density.fontScale >= 1.5f) screen / 3 else 200.dp
    // Buttons that arrive in front of those already there are not left out of sight.
    LaunchedEffect(chips.firstOrNull()?.id) { across.scrollTo(0) }
    // What is on its way is brought into view, clear of the fade at the end.
    LaunchedEffect(sent) {
        if (sent == null) return@LaunchedEffect
        withFrameNanos {}
        val chip = laid.at[sent] ?: return@LaunchedEffect
        val end = chip.last + with(density) { 24.dp.roundToPx() } - across.viewportSize
        if (end > across.value) across.scrollTo(end) else if (chip.first < across.value) across.scrollTo(chip.first)
    }
    Layout(
        {
            chips.forEachIndexed { at, command ->
                // Each its own: a command that comes in front must not take the tap of the one that stood there.
                key(commands.front, command.id) {
                    Chip(
                        command.name, { tap(command, null) },
                        // Read out by use, not one row after the other.
                        Modifier.wholeIn { window }.semantics { traversalIndex = at.toFloat() }.testTag("command-${command.id}"),
                        icon = sign(command.icon),
                        enabled = commands.free && !grey(command.id), busy = commands.sending == command.id, mono = command.alias,
                    )
                }
            }
        },
        modifier.semantics { isTraversalGroup = true }.onPlaced { window = it }.fadeEnd(across).horizontalScroll(across),
    ) { buttons, constraints ->
        val gap = 8.dp.roundToPx()
        // None is wider than the room: cut at an end, it would not be drawn at all.
        val placed = buttons.map { it.measure(Constraints(maxWidth = constraints.minWidth.coerceAtLeast(1))) }
        val fits = laid.fits
            ?: (placed.sumOf { it.width + gap } - gap <= constraints.minWidth - spare).also { laid.fits = it }
        val high = placed.maxOfOrNull { it.height } ?: 0
        val two = most > 1 && (tall[0] || !fits) && 0 in rows && 1 in rows &&
            constraints.maxHeight - 2 * high >= (under + least).roundToPx()
        if (two) tall[0] = true
        val ends = IntArray(2)
        val starts = placed.mapIndexed { at, button ->
            val row = if (two) rows[at] else 0
            ends[row].also { ends[row] += button.width + gap }
        }
        laid.at = chips.indices.associate { chips[it].id to starts[it]..starts[it] + placed[it].width }
        layout(maxOf(ends.max() - gap, constraints.minWidth), if (two) 2 * high else high) {
            placed.forEachIndexed { at, button: Placeable -> button.placeRelative(starts[at], if (two) rows[at] * high else 0) }
        }
    }
}
