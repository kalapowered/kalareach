// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The keys a phone keyboard lacks. Ctrl and Alt stick for one key; a double tap locks them. A
// swipe scrolls the row and types nothing; an arrow that is held repeats, or, if the finger then
// moves, drags the cursor.

package to.kala.reach.ui.terminal

import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import android.os.SystemClock
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.KeyboardHide
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.AwaitPointerEventScope
import androidx.compose.ui.input.pointer.PointerId
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.changedToUp
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import org.connectbot.terminal.VTermKey
import to.kala.reach.R
import to.kala.reach.design.fadeEnd
import to.kala.reach.design.wholeIn
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onPlaced
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.pressable
import to.kala.reach.design.LocalReducedMotion

/** How long a finger rests on an arrow before the arrow is held, and before it repeats. */
private const val HOLD_MS = 250L
private const val REPEAT_AFTER_MS = 400L
private const val REPEAT_MS = 80L

enum class Sticky { Off, Once, Locked }

/** Ctrl and Alt as the key row holds them. */
@Stable
class Modifiers {
    var ctrl by mutableStateOf(Sticky.Off)
    var alt by mutableStateOf(Sticky.Off)
    private var ctrlTapped = 0L
    private var altTapped = 0L

    fun tapCtrl(now: Long) {
        ctrl = next(ctrl, now - ctrlTapped)
        ctrlTapped = now
    }

    fun tapAlt(now: Long) {
        alt = next(alt, now - altTapped)
        altTapped = now
    }

    private fun next(state: Sticky, since: Long) = when {
        state == Sticky.Once && since < 400 -> Sticky.Locked
        state == Sticky.Off -> Sticky.Once
        else -> Sticky.Off
    }

    /** VTerm's bits: Shift 1, Alt 2, Ctrl 4. */
    val bits get() = (if (alt != Sticky.Off) 2 else 0) or (if (ctrl != Sticky.Off) 4 else 0)

    /** Lets go of what stuck for one key. */
    fun off() {
        ctrl = Sticky.Off
        alt = Sticky.Off
    }

    fun used() {
        if (ctrl == Sticky.Once) ctrl = Sticky.Off
        if (alt == Sticky.Once) alt = Sticky.Off
    }

    /** What the keyboard typed, with Ctrl and Alt applied to a single character. */
    fun apply(bytes: ByteArray): ByteArray {
        if ((ctrl == Sticky.Off && alt == Sticky.Off) || bytes.size != 1) return bytes
        var b = bytes[0].toInt() and 0xff
        // Keys such as Tab and Esc have had Ctrl and Alt applied already.
        if (b < 0x20) return bytes
        if (ctrl != Sticky.Off) {
            b = when (b) {
                in 'a'.code..'z'.code -> b - 'a'.code + 1
                in '@'.code..'_'.code -> b - '@'.code
                ' '.code -> 0
                '/'.code -> 31
                '?'.code -> 127
                else -> b
            }
        }
        val out = if (alt != Sticky.Off && b != 0x1b) byteArrayOf(0x1b, b.toByte()) else byteArrayOf(b.toByte())
        used()
        return out
    }
}

@Composable
fun KeyRow(
    mods: Modifiers,
    keyboard: Boolean,
    /** False while what is pressed would not be typed: a press begun then counts for nothing. */
    live: Boolean,
    send: (ByteArray) -> Unit,
    key: (Int, Int) -> Unit,
    // Ctrl and Alt are for a key, so they take hold only once a word still being built has gone.
    hold: (() -> Unit) -> Unit,
    toggleKeyboard: () -> Unit,
) {
    val p = kala
    var more by remember { mutableStateOf(false) }
    fun text(s: String) = send(mods.apply(s.toByteArray()))
    fun special(code: Int, extra: Int = 0) {
        val bits = mods.bits or extra
        mods.used()
        key(bits, code)
    }
    // In the dark the keys are outlined caps on the ground: a fill would hardly show against one.
    val tray = if (p.dark) Modifier.background(p.ground).drawBehind {
        val w = 1.dp.toPx()
        drawLine(p.line, Offset(0f, w / 2), Offset(size.width, w / 2), w)
    } else Modifier.background(p.fill)
    Row(Modifier.fillMaxWidth().then(tray).padding(horizontal = 4.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        val across = rememberScrollState()
        var window by remember { mutableStateOf<LayoutCoordinates?>(null) }
        val row = { window }
        Row(
            Modifier.weight(1f).onPlaced { window = it }.fadeEnd(across).horizontalScroll(across),
            horizontalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Key("esc", { special(VTermKey.ESCAPE) }, modifier = Modifier.wholeIn(row), enabled = live)
            Key("tab", { special(VTermKey.TAB) }, modifier = Modifier.wholeIn(row), enabled = live)
            // Shift+Tab changes an agent's mode and Enter answers a dialog, with no keyboard up.
            Key("⇧tab", { special(VTermKey.TAB, 1) }, label = stringResource(R.string.shift_tab), modifier = Modifier.wholeIn(row), enabled = live)
            val now = { System.currentTimeMillis() }
            Key("ctrl", { hold { mods.tapCtrl(now()) } }, held = mods.ctrl, modifier = Modifier.wholeIn(row), enabled = live)
            // Up to Enter fits an ordinary phone; the rest are a swipe away.
            Arrows(row, live) { code -> special(code) }
            Key("⏎", { special(VTermKey.ENTER) }, label = stringResource(R.string.enter_key), modifier = Modifier.wholeIn(row), enabled = live)
            Key("alt", { hold { mods.tapAlt(now()) } }, held = mods.alt, modifier = Modifier.wholeIn(row), enabled = live)
            Key("^C", { mods.used(); send(byteArrayOf(3)) }, label = stringResource(R.string.control_c), modifier = Modifier.wholeIn(row), enabled = live)
            Key("/", { text("/") }, modifier = Modifier.wholeIn(row), enabled = live)
            Key("|", { text("|") }, modifier = Modifier.wholeIn(row), enabled = live)
            Key("~", { text("~") }, modifier = Modifier.wholeIn(row), enabled = live)
            Key("-", { text("-") }, modifier = Modifier.wholeIn(row), enabled = live)
            Box {
                // The function keys are a list of their own, which takes the menu's place.
                var functions by remember { mutableStateOf(false) }
                Key(
                    "⋯", { functions = false; more = true }, label = stringResource(R.string.more_keys),
                    modifier = Modifier.wholeIn(row), enabled = live,
                )
                // Or it would open by itself, over what is typed, once the computer is back.
                LaunchedEffect(live) { if (!live) more = false }
                // A key from it would wait for the computer, and reach whatever runs by then.
                DropdownMenu(more && live, { more = false }) {
                    if (functions) {
                        FUNCTION_KEYS.forEachIndexed { n, keys ->
                            DropdownMenuItem({ Text("F${n + 1}") }, { more = false; mods.used(); send(keys.toByteArray()) })
                        }
                        return@DropdownMenu
                    }
                    val extra = listOf(
                        "Home" to VTermKey.HOME, "End" to VTermKey.END,
                        "Page Up" to VTermKey.PAGEUP, "Page Down" to VTermKey.PAGEDOWN, "Delete" to VTermKey.DEL,
                    )
                    for ((name, code) in extra) DropdownMenuItem({ Text(name) }, { more = false; special(code) })
                    DropdownMenuItem({ Text("Ctrl+D") }, { more = false; send(byteArrayOf(4)) })
                    DropdownMenuItem({ Text("Ctrl+Z") }, { more = false; send(byteArrayOf(26)) })
                    DropdownMenuItem({ Text("Ctrl+R") }, { more = false; send(byteArrayOf(18)) })
                    DropdownMenuItem(
                        { Text(stringResource(R.string.function_keys)) }, { functions = true },
                        trailingIcon = { Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null) },
                    )
                }
            }
        }
        Box(Modifier.padding(start = 4.dp)) {
            val name = stringResource(if (keyboard) R.string.hide_keyboard else R.string.show_keyboard)
            Box(
                Modifier
                    .height(48.dp)
                    .widthIn(min = 48.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .background(if (keyboard) p.fillStrong else p.surface)
                    .then(if (p.dark && !keyboard) Modifier.border(1.dp, p.line, RoundedCornerShape(10.dp)) else Modifier)
                    .pressable(toggleKeyboard, label = name)
                    .testTag("keyboard"),
                contentAlignment = Alignment.Center,
            ) { Icon(if (keyboard) Icons.Rounded.KeyboardHide else Icons.Rounded.Keyboard, name) }
        }
    }
}

/** F1 to F12, as xterm sends them. */
private val FUNCTION_KEYS = listOf("OP", "OQ", "OR", "OS", "[15~", "[17~", "[18~", "[19~", "[20~", "[21~", "[23~", "[24~")
    .map { "\u001B$it" }

@Composable
private fun Key(
    text: String,
    onClick: () -> Unit,
    label: String? = null,
    held: Sticky = Sticky.Off,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    val haptics = LocalHapticFeedback.current
    val touch = Modifier.pressable({
        haptics.performHapticFeedback(HapticFeedbackType.VirtualKey)
        onClick()
    }, enabled)
    Cap(text, label, held, touch, modifier = modifier)
}

/** How a key looks; [touch] is what it does. */
@Composable
private fun Cap(
    text: String,
    label: String?,
    held: Sticky,
    touch: Modifier,
    down: Boolean = false,
    modifier: Modifier = Modifier,
) {
    val p = kala
    val state = when (held) {
        Sticky.Off -> null
        Sticky.Once -> stringResource(R.string.held)
        Sticky.Locked -> stringResource(R.string.locked)
    }
    Box(
        modifier
            .height(48.dp)
            .widthIn(min = 36.dp)
            .clip(RoundedCornerShape(10.dp))
            .background(
                when (held) {
                    Sticky.Off -> if (down) p.fillStrong else p.surface
                    Sticky.Once -> p.sageTint
                    Sticky.Locked -> p.sage
                })
            .then(if (p.dark && held == Sticky.Off) Modifier.border(1.dp, p.line, RoundedCornerShape(10.dp)) else Modifier)
            .then(touch)
            .semantics {
                if (label != null) contentDescription = label
                if (state != null) stateDescription = state
            }
            .padding(horizontal = 4.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, style = Type.monoSmall, color = if (held == Sticky.Locked) p.onSage else p.ink)
    }
}

/** The four arrows. */
@Composable
private fun Arrows(row: () -> LayoutCoordinates?, live: Boolean, move: (Int) -> Unit) {
    Arrow("←", VTermKey.LEFT, stringResource(R.string.left), move, Modifier.wholeIn(row), live)
    Arrow("↑", VTermKey.UP, stringResource(R.string.up), move, Modifier.wholeIn(row), live)
    Arrow("↓", VTermKey.DOWN, stringResource(R.string.down), move, Modifier.wholeIn(row), live)
    Arrow("→", VTermKey.RIGHT, stringResource(R.string.right), move, Modifier.wholeIn(row), live)
}

/** One arrow: a tap is one step; held, it repeats or, if the finger moves, drags the cursor. */
@Composable
internal fun Arrow(
    text: String,
    code: Int,
    label: String,
    move: (Int) -> Unit,
    modifier: Modifier = Modifier,
    /** A change of this ends a finger's hold, so that what began before doesn't count after. */
    enabled: Boolean = true,
) {
    val reduced = LocalReducedMotion.current
    val haptics = LocalHapticFeedback.current
    // The gesture outlives the composition that started it, so it reads what is current.
    val send by rememberUpdatedState(move)
    var down by remember { mutableStateOf(false) }
    val touch = Modifier
        .graphicsLayer {
            scaleX = if (down && !reduced) 0.97f else 1f
            scaleY = scaleX
        }
        .pointerInput(code, enabled) {
            if (!enabled) return@pointerInput
            awaitEachGesture {
                val first = awaitFirstDown()
                down = true
                val tap = {
                    haptics.performHapticFeedback(HapticFeedbackType.VirtualKey)
                    send(code)
                }
                try {
                    when (early(first, HOLD_MS)) {
                        Early.Up -> tap()
                        // A swipe: the row takes it and scrolls.
                        Early.Moved -> {}
                        Early.Still -> {
                            haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                            hold(first, send, code)
                        }
                    }
                } finally {
                    down = false
                }
            }
        }
        // Merged, so that TalkBack stops once: at a button with the arrow's name.
        .semantics(mergeDescendants = true) {
            role = Role.Button
            if (!enabled) disabled()
            onClick { send(code); true }
        }
    Cap(text, label, Sticky.Off, touch, down, modifier)
}

private enum class Early { Up, Moved, Still }

/** What the finger does in the first [millis]. Nothing is consumed, so that a swipe still scrolls. */
private suspend fun AwaitPointerEventScope.early(first: PointerInputChange, millis: Long): Early =
    withTimeoutOrNull(millis) {
        var seen: Early? = null
        while (seen == null) {
            val change = awaitPointerEvent().changes.firstOrNull { it.id == first.id }
            seen = when {
                change == null -> Early.Moved
                // A fast swipe can end with the first event that shows how far it went.
                (change.position - first.position).getDistance() > viewConfiguration.touchSlop -> Early.Moved
                change.changedToUp() -> Early.Up
                change.isConsumed -> Early.Moved
                else -> null
            }
        }
        seen
    } ?: Early.Still

/**
 * The arrow is held: the finger is the key's now. Resting, it repeats; moving, it drags the cursor,
 * a step for every few pixels; lifted before either, it was a tap.
 */
private suspend fun AwaitPointerEventScope.hold(first: PointerInputChange, send: (Int) -> Unit, code: Int) {
    val id = first.id
    var at = first.position
    var moved = Offset.Zero
    var dragging = false
    var repeated = false
    // A moment, not a wait after the last event: a resting finger still sends events.
    var repeatAt = SystemClock.uptimeMillis() + REPEAT_AFTER_MS - HOLD_MS
    val step = 14.dp.toPx()
    while (true) {
        // Never nothing or less: the pointer scope fails on a wait that has already passed.
        val change = next(id, if (dragging) null else (repeatAt - SystemClock.uptimeMillis()).coerceAtLeast(1))
        if (change == null) {
            send(code)
            repeated = true
            repeatAt = SystemClock.uptimeMillis() + REPEAT_MS
            continue
        }
        if (change.changedToUp()) {
            change.consume()
            if (!dragging && !repeated) send(code)
            return
        }
        if (!change.pressed) return
        change.consume()
        if (!dragging && (change.position - first.position).getDistance() <= viewConfiguration.touchSlop) continue
        dragging = true
        moved += change.position - at
        at = change.position
        var x = moved.x
        var y = moved.y
        while (x >= step) { send(VTermKey.RIGHT); x -= step }
        while (x <= -step) { send(VTermKey.LEFT); x += step }
        while (y >= step * 2) { send(VTermKey.DOWN); y -= step * 2 }
        while (y <= -step * 2) { send(VTermKey.UP); y += step * 2 }
        moved = Offset(x, y)
    }
}

/** The finger's next event, or null after [millis] without one. */
private suspend fun AwaitPointerEventScope.next(id: PointerId, millis: Long?): PointerInputChange? =
    if (millis == null) of(id) else withTimeoutOrNull(millis) { of(id) }

private suspend fun AwaitPointerEventScope.of(id: PointerId): PointerInputChange {
    while (true) {
        awaitPointerEvent().changes.firstOrNull { it.id == id }?.let { return it }
    }
}
