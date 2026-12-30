// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Writes out the repeats (REP, CSI n b) in a terminal's output. The terminal view's library breaks
// the line one column early where a repeat ends next to the right edge, so that a ruled line takes
// two rows and the cursor stands on the wrong one.
// TODO(termlib): remove once its repeat leaves the cursor at the edge as typed text does.

package to.kala.reach.ui.terminal

import java.io.ByteArrayOutputStream

private const val ESC = 0x1b
private const val BEL = 0x07
private const val CAN = 0x18
private const val SUB = 0x1a

/** More than the widest grid, so that no program can make the terminal write without end. */
private const val MOST = 1000

/** What one piece of output may grow by. A repeat beyond it is left to the terminal. */
private const val ROOM = 1 shl 20

/** The bytes of one character with its marks; no writing system stacks more. */
private const val LONGEST = 32

class Repeats {
    private enum class At { Text, Escape, Intermediate, Control, Words, WordsEscape }

    private var at = At.Text

    /** The last character printed, with the marks on it: what a repeat repeats. */
    private val last = ByteArrayOutputStream()

    /** A character of several bytes as it arrives, and how many are still to come. */
    private val coming = ByteArrayOutputStream()
    private var more = 0

    private var count = 0

    /** Nothing but digits so far: any other control sequence that ends in "b" is not a repeat. */
    private var plain = true
    private var intermediate = false

    fun reset() {
        at = At.Text
        last.reset()
        more = 0
    }

    fun filter(input: ByteArray): ByteArray {
        if (at == At.Text && input.indexOf(ESC.toByte()) < 0) {
            input.forEach { printed(it.toInt() and 0xff) }
            return input
        }
        val out = ByteArrayOutputStream(input.size + 64)
        var room = ROOM
        for (byte in input) {
            val b = byte.toInt() and 0xff
            if (at == At.Control && b == 'b'.code && plain && last.size() > 0) {
                val times = count.coerceAtLeast(1)
                if (times * last.size() <= room) {
                    room -= times * last.size()
                    // The terminal drops the sequence it has begun, and gets the characters themselves.
                    out.write(CAN)
                    repeat(times) { last.writeTo(out) }
                    at = At.Text
                    continue
                }
            }
            out.write(b)
            when (at) {
                At.Text -> if (b == ESC) at = At.Escape else printed(b)
                At.Escape -> escaped(b)
                At.Intermediate -> when {
                    b == ESC -> at = At.Escape
                    b == CAN || b == SUB || b in 0x30..0x7e -> at = At.Text
                }
                // What ends or spoils a sequence here does so as in the terminal's own reader.
                At.Control -> when {
                    // The shift to the other character set counts also from inside a sequence.
                    b == 0x0e || b == 0x0f -> last.reset()
                    b == ESC -> at = At.Escape
                    b == CAN || b == SUB || b in 0x40..0x7e -> at = At.Text
                    b in 0x30..0x3f && intermediate -> at = At.Text
                    b in '0'.code..'9'.code -> count = minOf(count * 10 + (b - '0'.code), MOST)
                    b in 0x30..0x3f -> plain = false
                    b in 0x20..0x2f -> {
                        intermediate = true
                        plain = false
                    }
                    b >= 0x80 -> {
                        at = At.Text
                        printed(b)
                    }
                }
                // A title, a link or other words that are not printed.
                At.Words -> when (b) {
                    BEL, CAN, SUB -> at = At.Text
                    ESC -> at = At.WordsEscape
                }
                // What follows an escape inside them is a plain escape, "[" too.
                At.WordsEscape -> at = when (b) {
                    in 0x20..0x2f -> At.Intermediate
                    ESC -> At.Escape
                    else -> At.Text
                }
            }
        }
        return out.toByteArray()
    }

    /** The byte that follows an escape. */
    private fun escaped(b: Int) {
        // Another character set draws other signs for the same bytes: the terminal repeats those.
        if (b == '('.code || b == ')'.code) last.reset()
        at = when {
            b == '['.code -> {
                count = 0
                plain = true
                intermediate = false
                At.Control
            }
            b == ']'.code || b == 'P'.code || b == '_'.code || b == '^'.code || b == 'X'.code -> At.Words
            b in 0x20..0x2f -> At.Intermediate
            b == CAN || b == SUB || b in 0x30..0x7e -> At.Text
            else -> At.Escape
        }
    }

    private fun printed(b: Int) {
        when {
            // The shift to the other character set and back.
            b == 0x0e || b == 0x0f -> last.reset()
            b < 0x20 || b == 0x7f -> {}
            b < 0x80 -> {
                more = 0
                last.reset()
                last.write(b)
            }
            b >= 0xc0 -> {
                coming.reset()
                coming.write(b)
                more = if (b >= 0xf0) 3 else if (b >= 0xe0) 2 else 1
            }
            more > 0 -> {
                coming.write(b)
                if (--more == 0) {
                    val character = coming.toByteArray().decodeToString()
                    // A mark, or what joins two signs into one, goes with what is before it.
                    val kind = Character.getType(character.codePointAt(0)).toByte()
                    if (kind != Character.NON_SPACING_MARK && kind != Character.COMBINING_SPACING_MARK &&
                        kind != Character.ENCLOSING_MARK && kind != Character.FORMAT
                    ) last.reset()
                    if (last.size() + coming.size() <= LONGEST) coming.writeTo(last)
                }
            }
        }
    }
}
