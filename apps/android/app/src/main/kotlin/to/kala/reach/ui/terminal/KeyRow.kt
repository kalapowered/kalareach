// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The keys a phone keyboard lacks. Ctrl and Alt stick for one key; a double tap locks them. A drag
// across the arrows moves the cursor.

package to.kala.reach.ui.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectDragGestures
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
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import org.connectbot.terminal.VTermKey
import to.kala.reach.R
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.pressable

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
    agent: Boolean,
    keyboard: Boolean,
    send: (ByteArray) -> Unit,
    key: (Int, Int) -> Unit,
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
    Row(Modifier.fillMaxWidth().background(p.fill).padding(horizontal = 4.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Row(Modifier.weight(1f).horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(2.dp)) {
            Key("esc", { special(VTermKey.ESCAPE) })
            Key("tab", { special(VTermKey.TAB) })
            val now = { System.currentTimeMillis() }
            Key("ctrl", { mods.tapCtrl(now()) }, held = mods.ctrl)
            // The first seven fit on the narrowest phone; the rest are a swipe away.
            Arrows { code -> special(code) }
            Key("alt", { mods.tapAlt(now()) }, held = mods.alt)
            if (agent) Key("⇧tab", { special(VTermKey.TAB, 1) }, label = stringResource(R.string.shift_tab))
            Key("|", { text("|") })
            Key("/", { text("/") })
            Key("~", { text("~") })
            Key("-", { text("-") })
            Box {
                Key("⋯", { more = true }, label = stringResource(R.string.more_keys))
                DropdownMenu(more, { more = false }) {
                    val extra = listOf(
                        "Home" to VTermKey.HOME, "End" to VTermKey.END,
                        "Page Up" to VTermKey.PAGEUP, "Page Down" to VTermKey.PAGEDOWN, "Delete" to VTermKey.DEL,
                    )
                    for ((name, code) in extra) DropdownMenuItem({ Text(name) }, { more = false; special(code) })
                    DropdownMenuItem({ Text("Ctrl+C") }, { more = false; send(byteArrayOf(3)) })
                    DropdownMenuItem({ Text("Ctrl+D") }, { more = false; send(byteArrayOf(4)) })
                    DropdownMenuItem({ Text("Ctrl+Z") }, { more = false; send(byteArrayOf(26)) })
                    DropdownMenuItem({ Text("Ctrl+R") }, { more = false; send(byteArrayOf(18)) })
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
                    .pressable(toggleKeyboard, label = name)
                    .testTag("keyboard"),
                contentAlignment = Alignment.Center,
            ) { Icon(if (keyboard) Icons.Rounded.KeyboardHide else Icons.Rounded.Keyboard, name) }
        }
    }
}

@Composable
private fun Key(text: String, onClick: () -> Unit, label: String? = null, held: Sticky = Sticky.Off, modifier: Modifier = Modifier) {
    val p = kala
    val haptics = LocalHapticFeedback.current
    val state = when (held) {
        Sticky.Off -> null
        Sticky.Once -> stringResource(R.string.held)
        Sticky.Locked -> stringResource(R.string.locked)
    }
    Box(
        modifier
            .height(48.dp)
            .widthIn(min = 48.dp)
            .clip(RoundedCornerShape(10.dp))
            .background(
                when (held) {
                    Sticky.Off -> p.surface
                    Sticky.Once -> p.sageTint
                    Sticky.Locked -> p.sage
                })
            .pressable({
                haptics.performHapticFeedback(HapticFeedbackType.VirtualKey)
                onClick()
            })
            .semantics {
                if (label != null) contentDescription = label
                if (state != null) stateDescription = state
            }
            .padding(horizontal = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, style = Type.monoSmall, color = if (held == Sticky.Locked) p.onSage else p.ink)
    }
}

/** The four arrows; a drag across them moves the cursor a step for every few pixels. */
@Composable
private fun Arrows(move: (Int) -> Unit) {
    Row(
        Modifier.pointerInput(Unit) {
            var x = 0f
            var y = 0f
            val step = 14.dp.toPx()
            detectDragGestures(onDragStart = { x = 0f; y = 0f }) { change, amount ->
                change.consume()
                x += amount.x
                y += amount.y
                while (x >= step) { move(VTermKey.RIGHT); x -= step }
                while (x <= -step) { move(VTermKey.LEFT); x += step }
                while (y >= step * 2) { move(VTermKey.DOWN); y -= step * 2 }
                while (y <= -step * 2) { move(VTermKey.UP); y += step * 2 }
            }
        },
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        Key("←", { move(VTermKey.LEFT) }, label = stringResource(R.string.left))
        Key("↑", { move(VTermKey.UP) }, label = stringResource(R.string.up))
        Key("↓", { move(VTermKey.DOWN) }, label = stringResource(R.string.down))
        Key("→", { move(VTermKey.RIGHT) }, label = stringResource(R.string.right))
    }
}
