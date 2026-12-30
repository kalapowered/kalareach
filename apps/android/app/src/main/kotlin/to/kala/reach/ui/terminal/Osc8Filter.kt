// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Takes the hyperlink marks (OSC 8) out of a terminal's output. The terminal view keeps a link on
// text that was written over, and a tap would open the old address. Plain addresses are still
// found and can be tapped.
// TODO(termlib): remove once the view drops a link when its text is overwritten.

package to.kala.reach.ui.terminal

import java.io.ByteArrayOutputStream

private const val ESC: Byte = 0x1b
private const val BEL: Byte = 0x07
private const val CAN: Byte = 0x18
private const val SUB: Byte = 0x1a
private const val DEL: Byte = 0x7f

/** Longer than any address; a sequence that never ends must not eat the rest of the output. */
private const val LIMIT = 8192

class Osc8Filter {
    private enum class At { Text, Escape, Number, Body, BodyEscape }

    private var at = At.Text
    private var dropped = 0

    /** The start of a sequence that may still turn out to be another one, and the number it has. */
    private val held = ByteArrayOutputStream()
    private var number = 0

    fun reset() {
        at = At.Text
        held.reset()
    }

    fun filter(input: ByteArray): ByteArray {
        if (at == At.Text && input.indexOf(ESC) < 0) return input
        val out = ByteArrayOutputStream(input.size + 4)
        fun release() {
            held.writeTo(out)
            reset()
        }
        /** A control that the terminal acts on or passes over in the middle of a sequence, and goes on. */
        fun within(b: Byte) = b in 0..0x1f && b != ESC && b != BEL && b != CAN && b != SUB || b == DEL
        // CAN takes the terminal out of what it may still have of an escape that was let through.
        fun drop() {
            out.write(CAN.toInt())
            held.reset()
        }
        fun take(b: Byte) {
            // What grows past the limit is dropped: let through, the terminal would still act on it.
            if ((at == At.Escape || at == At.Number) && held.size() >= LIMIT) {
                drop()
                at = At.Text
            }
            when (at) {
                At.Text -> if (b == ESC) {
                    at = At.Escape
                    held.write(b.toInt())
                } else {
                    out.write(b.toInt())
                }
                At.Escape -> when {
                    b == ']'.code.toByte() -> {
                        at = At.Number
                        number = 0
                        held.write(b.toInt())
                    }
                    // Here the terminal also goes on over BEL and every byte from 0x80 up.
                    within(b) || b == BEL || b < 0 -> held.write(b.toInt())
                    else -> {
                        release()
                        take(b)
                    }
                }
                // The terminal reads the number as a number: "08" is 8 too.
                At.Number -> when {
                    b in '0'.code..'9'.code || within(b) -> {
                        if (!within(b)) number = minOf(number * 10 + (b - '0'.code), 1000)
                        held.write(b.toInt())
                    }
                    // Whatever else follows the number starts the address, a ";" or not.
                    number == 8 && b != BEL && b != ESC && b != CAN && b != SUB -> {
                        drop()
                        at = At.Body
                        dropped = 0
                    }
                    else -> {
                        release()
                        take(b)
                    }
                }
                At.Body -> when {
                    b == BEL || b == CAN || b == SUB -> at = At.Text
                    b == ESC -> at = At.BodyEscape
                    ++dropped > LIMIT -> at = At.Text
                }
                At.BodyEscape -> if (b == '\\'.code.toByte()) {
                    at = At.Text
                } else {
                    at = At.Text
                    take(ESC)
                    take(b)
                }
            }
        }
        input.forEach(::take)
        return out.toByteArray()
    }
}
