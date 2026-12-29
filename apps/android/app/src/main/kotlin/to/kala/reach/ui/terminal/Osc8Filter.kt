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

/** Longer than any address; a sequence that never ends must not eat the rest of the output. */
private const val LIMIT = 8192

class Osc8Filter {
    private enum class At { Text, Escape, Osc, Eight, Body, BodyEscape }

    private var at = At.Text
    private var dropped = 0

    fun reset() {
        at = At.Text
    }

    fun filter(input: ByteArray): ByteArray {
        if (at == At.Text && input.indexOf(ESC) < 0) return input
        val out = ByteArrayOutputStream(input.size + 4)
        fun release() {
            when (at) {
                At.Escape -> out.write(ESC.toInt())
                At.Osc -> { out.write(ESC.toInt()); out.write(']'.code) }
                At.Eight -> { out.write(ESC.toInt()); out.write(']'.code); out.write('8'.code) }
                else -> {}
            }
            at = At.Text
        }
        fun take(b: Byte) {
            when (at) {
                At.Text -> if (b == ESC) at = At.Escape else out.write(b.toInt())
                At.Escape -> if (b == ']'.code.toByte()) at = At.Osc else { release(); take(b) }
                At.Osc -> if (b == '8'.code.toByte()) at = At.Eight else { release(); take(b) }
                At.Eight -> if (b == ';'.code.toByte()) {
                    at = At.Body
                    dropped = 0
                } else {
                    release()
                    take(b)
                }
                At.Body -> when {
                    b == BEL || b == CAN || b == SUB -> at = At.Text
                    b == ESC -> at = At.BodyEscape
                    ++dropped > LIMIT -> at = At.Text
                }
                At.BodyEscape -> if (b == '\\'.code.toByte()) {
                    at = At.Text
                } else {
                    at = At.Escape
                    take(b)
                }
            }
        }
        input.forEach(::take)
        return out.toByteArray()
    }
}
