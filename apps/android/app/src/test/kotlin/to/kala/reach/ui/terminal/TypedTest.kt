// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.terminal

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TypedTest {
    private fun assertSends(expected: String, given: String) =
        assertArrayEquals(expected.toByteArray(), typed(given.toByteArray()))

    @Test
    fun text_that_a_keyboard_puts_in_loses_its_control_characters() {
        assertSends("rm -rf a\tb\r", "rm\u0003 -rf\u0004 a\tb\r")
        assertSends("ls[201~\r", "ls\u001b[201~\u009b\u007f\r")
        assertSends("\u001b[A[A", "\u001b[A\u001b[A")
    }

    @Test
    fun the_last_piece_of_a_long_paste_keeps_its_end() {
        assertSends("the end\u001b[201~", "the end\u001b[201~")
    }

    @Test
    fun ctrl_with_a_key_sends_the_byte_a_terminal_always_has() {
        fun sends(expected: String, given: String) = assertArrayEquals(expected.toByteArray(), legacy(given.toByteArray()))
        sends("\u001b", "\u001b[91;5u")
        sends("\r", "\u001b[109;5u")
        sends("\n", "\u001b[106;5u")
        sends("\t", "\u001b[105;5u")
        sends("\u001f", "\u001b[47;5u")
        sends("\u0000", "\u001b[32;5u")
        sends("\u0008", "\u001b[127;5u")
        sends("\r", "\u001b[13;5u")
        sends("\u001b\r", "\u001b[109;7u")
        for (other in listOf("\u001b[86;5u", "\u001b[13;2u", "\u001b[1;5C", "\u001b[A", "u", "\u001b[200~u")) {
            sends(other, other)
        }
    }

    @Test
    fun what_keys_and_the_terminal_send_stays() {
        for (key in listOf("\u0003", "\u001b", "\u007f", "\u001b[A", "\u001b[1;5C", "\u001bOP", "\u001bx", "\u001b\r", "\u001b\u007f", "\u001b\u0008", "\u001b\u0001", "\u001b\u0003", "é")) {
            assertSends(key, key)
        }
        assertSends("\u001b[200~two\rlines\u001b[201~", "\u001b[200~two\rlines\u001b[201~")
        assertSends("\u001b]11;rgb:0000/0000/0000\u0007", "\u001b]11;rgb:0000/0000/0000\u0007")
    }

    @Test
    fun text_with_a_line_end_is_not_typed_as_it_is() {
        assertTrue(runsLines("echo one\recho two\r"))
        assertTrue(runsLines("rm x\n"))
        assertTrue(runsLines("\u001b:!cmd\r"))
        // A key, a word, and Enter alone, with Alt or with the newline mode.
        for (key in listOf("\r", "\n", "\r\n", "\u001b\r", "echo", "a\tb", "\u001b[A")) assertFalse(runsLines(key))
    }

    private fun Pastes.handsBack(piece: String) = handsBack(piece.toByteArray())

    @Test
    fun a_paste_that_comes_back_is_known_once() {
        val pastes = Pastes()
        assertFalse(pastes.handsBack("a\nb"))
        pastes.expect("a\nb")
        pastes.expect("c\nd")
        assertFalse(pastes.handsBack("a\rb"))
        assertTrue(pastes.handsBack("\u001b[200~c\nd\u001b[201~"))
        assertTrue(pastes.handsBack("a\nb"))
        assertFalse(pastes.handsBack("a\nb"))
    }

    @Test
    fun a_long_paste_that_comes_back_in_pieces_is_known_to_its_end() {
        val text = (0 until 900).joinToString("") { "$it: Größe, naïve, 🎉 and a line end\n" }
        for (whole in listOf(text, "\u001b[200~$text\u001b[201~").map { it.toByteArray() }) {
            val pastes = Pastes()
            pastes.expect(text)
            // What a person typed just before isn't taken for its start.
            assertFalse(pastes.handsBack(text.substring(0, 1)))
            // As the view hands it over: every 16 KB or so, wherever a letter happens to be.
            val cuts = (0 until whole.size step 16_391).map { whole.copyOfRange(it, minOf(it + 16_391, whole.size)) }
            assertTrue(cuts.size > 2)
            for (piece in cuts) assertTrue(pastes.handsBack(piece))
            assertFalse(pastes.handsBack(cuts.last()))
        }
    }

    @Test
    fun the_mark_at_the_end_may_come_alone() {
        val text = "x\n".repeat(8_192)
        val pastes = Pastes()
        pastes.expect(text)
        assertTrue(pastes.handsBack("\u001b[200~$text"))
        // A program's question in between is answered as ever.
        assertFalse(pastes.handsBack("\u001b[?1;2c"))
        assertTrue(pastes.handsBack("\u001b[201~"))
    }
}
