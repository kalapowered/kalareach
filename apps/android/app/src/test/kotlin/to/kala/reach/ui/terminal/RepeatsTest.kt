// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.terminal

import org.junit.Assert.assertEquals
import org.junit.Test

private const val E = "\u001b"
private const val B = "\u0007"
/** What drops the sequence the terminal has begun. */
private const val C = "\u0018"

class RepeatsTest {
    /** What the terminal gets when the output arrives in the given pieces. */
    private fun through(vararg pieces: String): String {
        val repeats = Repeats()
        return pieces.joinToString("") { repeats.filter(it.toByteArray()).decodeToString() }
    }

    @Test
    fun writesOutARuledLine() {
        assertEquals("─$E[53$C" + "─".repeat(53) + "─", through("─$E[53b─"))
        assertEquals("a$E[${C}a", through("a$E[b"))
        assertEquals("a$E[0${C}a", through("a$E[0b"))
    }

    @Test
    fun repeatsWhatWasPrintedInAnEarlierPiece() {
        assertEquals("a$E[3${C}aaa", through("a", "$E[", "3b"))
        assertEquals("é$E[2${C}éé", through("é", "$E[2b"))
    }

    @Test
    fun looksPastControlsColoursAndTitles() {
        assertEquals("x\r\n$E[2${C}xx", through("x\r\n$E[2b"))
        assertEquals("y$E[38;2;1;2;3m$E[2${C}yy", through("y$E[38;2;1;2;3m$E[2b"))
        assertEquals("z$E]2;title$B$E[1${C}z", through("z$E]2;title$B$E[1b"))
        assertEquals("z$E]8;;https://example.org$E\\$E[1${C}z", through("z$E]8;;https://example.org$E\\$E[1b"))
        assertEquals("q$E=$E[1${C}q", through("q$E=$E[1b"))
    }

    @Test
    fun keepsAMarkWithItsLetter() {
        assertEquals("e\u0301$E[1${C}e\u0301", through("e\u0301$E[1b"))
    }

    @Test
    fun readsBrokenSequencesAsTheTerminalDoes() {
        // An escape in a title ends it, and "[" is then no start of a sequence.
        assertEquals("z$E]0;t$E[5b", through("z$E]0;t$E[5b"))
        // A parameter after an intermediate byte ends the sequence; the "A" is printed.
        assertEquals("x$E[ 1A$E[2${C}AA", through("x$E[ 1A$E[2b"))
        // A character that is no part of a sequence ends it.
        assertEquals("a$E[é5$E[1${C}5", through("a$E[é5$E[1b"))
    }

    @Test
    fun leavesARepeatToTheTerminalWhereItDrawsOtherSigns() {
        assertEquals("$E(0q$E(B$E[2b", through("$E(0q$E(B$E[2b"))
        assertEquals("q\u000f$E[2b", through("q\u000f$E[2b"))
    }

    @Test
    fun cannotBeMadeToWriteWithoutEnd() {
        val repeats = Repeats()
        val flood = ("─" + "$E[1000b".repeat(2_000)).toByteArray()
        assert(repeats.filter(flood).size < (1 shl 20) + flood.size + 10_000)
        val marks = ("a" + "\u0301".repeat(10_000) + "$E[1000b").toByteArray()
        assert(Repeats().filter(marks).size < marks.size + 40_000)
    }

    @Test
    fun leavesEverythingElseAlone() {
        for (output in listOf("$E[1b", "a$E[?3b", "a$E[1;2b", "a$E[3 b", "a$E[2Kb", "a$E]2;5b$B")) {
            assertEquals(output, through(output))
        }
    }
}
