// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.terminal

import org.junit.Assert.assertEquals
import org.junit.Test

private const val E = "\u001b"
private const val B = "\u0007"

class Osc8FilterTest {
    /** What the terminal gets when the output arrives in the given pieces. */
    private fun through(vararg pieces: String): String {
        val filter = Osc8Filter()
        return pieces.joinToString("") { filter.filter(it.toByteArray()).decodeToString() }
    }

    @Test
    fun takesLinkMarksAndKeepsTheirText() {
        assertEquals("see docs now", through("see $E]8;;https://example.org/a${B}docs$E]8;;$B now"))
        assertEquals("docs", through("$E]8;id=1;https://example.org$E\\docs$E]8;;$E\\"))
    }

    @Test
    fun readsTheNumberAsANumber() {
        assertEquals("docs", through("$E]08;;https://example.org${B}docs$E]008;;$B"))
        assertEquals("docs", through("$E]\r8;;https://example.org${B}docs"))
        assertEquals("docs", through("$E\u0000]8;;https://example.org${B}docs"))
    }

    @Test
    fun leavesOtherSequencesAlone() {
        for (other in listOf("$E]0;title$B", "$E]52;c;aGk=$B", "$E]80;x$B", "$E[8;1H", "$E]8$B", "${E}7")) {
            assertEquals(other, through(other))
        }
    }

    @Test
    fun holdsASequenceThatComesInPieces() {
        assertEquals("ab", through("a$E", "]0", "8;;https://exa", "mple.org$E", "\\b"))
        assertEquals("a$E]0;t${B}b", through("a$E", "]", "0;t${B}b"))
    }
}
