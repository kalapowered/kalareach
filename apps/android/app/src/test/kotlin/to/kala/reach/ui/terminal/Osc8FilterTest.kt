// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.terminal

import org.junit.Assert.assertEquals
import org.junit.Test

private const val E = "\u001b"
private const val B = "\u0007"
/** What stands where a mark was. */
private const val C = "\u0018"

class Osc8FilterTest {
    /** What the terminal gets when the output arrives in the given pieces. */
    private fun through(vararg pieces: String): String {
        val filter = Osc8Filter()
        return pieces.joinToString("") { filter.filter(it.toByteArray()).decodeToString() }
    }

    @Test
    fun takesLinkMarksAndKeepsTheirText() {
        assertEquals("see ${C}docs$C now", through("see $E]8;;https://example.org/a${B}docs$E]8;;$B now"))
        assertEquals("${C}docs$C", through("$E]8;id=1;https://example.org$E\\docs$E]8;;$E\\"))
    }

    @Test
    fun readsTheNumberAsANumber() {
        assertEquals("${C}docs$C", through("$E]08;;https://example.org${B}docs$E]008;;$B"))
        assertEquals("${C}docs", through("$E]\r8;;https://example.org${B}docs"))
        assertEquals("${C}docs", through("$E\u0000]8;;https://example.org${B}docs"))
    }

    @Test
    fun takesAMarkThatTheTerminalWouldStillRead() {
        // It goes on over these, and reads what follows the number without a ";" too.
        for (mark in listOf("$E\u007f]8", "$E\u0007]8", "$E\u0080]8", "$E]\u007f8", "$E]8x")) {
            assertEquals("${C}docs", through("$mark;;https://example.org${B}docs"))
        }
    }

    @Test
    fun dropsWhatGrowsPastTheLimit() {
        assertEquals("${C}]8;;u$E\\", through(E + "\u0000".repeat(8191) + "]8;;u$E\\"))
        assertEquals("${C}8;;u$E\\", through("$E]" + "0".repeat(8190) + "8;;u$E\\"))
    }

    @Test
    fun cancelsTheEscapeThatAMarkLeavesBehind() {
        // Without the CAN the terminal would join the first escape to the "]" after the mark.
        assertEquals("$E$C]8;;u$E\\", through("$E$E]8;;x${B}]8;;u$E\\"))
    }

    @Test
    fun leavesOtherSequencesAlone() {
        for (other in listOf("$E]0;title$B", "$E]52;c;aGk=$B", "$E]80;x$B", "$E[8;1H", "$E]8$B", "${E}7")) {
            assertEquals(other, through(other))
        }
    }

    @Test
    fun holdsASequenceThatComesInPieces() {
        assertEquals("a${C}b", through("a$E", "]0", "8;;https://exa", "mple.org$E", "\\b"))
        assertEquals("a$E]0;t${B}b", through("a$E", "]", "0;t${B}b"))
    }
}
