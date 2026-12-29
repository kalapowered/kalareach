// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.terminal

import org.junit.Assert.assertArrayEquals
import org.junit.Test

class TypedTest {
    private fun assertSends(expected: String, given: String) =
        assertArrayEquals(expected.toByteArray(), typed(given.toByteArray()))

    @Test
    fun text_that_a_keyboard_puts_in_loses_its_control_characters() {
        assertSends("rm -rf a\tb\r", "rm\u0003 -rf\u0004 a\tb\r")
        assertSends("ls[201~\r", "ls\u001b[201~\u009b\u007f\r")
    }

    @Test
    fun what_keys_and_the_terminal_send_stays() {
        for (key in listOf("\u0003", "\u001b", "\u007f", "\u001b[A", "\u001b[1;5C", "\u001bOP", "\u001bx", "\u001b\r", "é")) {
            assertSends(key, key)
        }
        assertSends("\u001b[200~two\rlines\u001b[201~", "\u001b[200~two\rlines\u001b[201~")
        assertSends("\u001b]11;rgb:0000/0000/0000\u0007", "\u001b]11;rgb:0000/0000/0000\u0007")
    }
}
