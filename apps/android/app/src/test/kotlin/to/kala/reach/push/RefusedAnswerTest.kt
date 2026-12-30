// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import org.junit.Assert.assertEquals
import org.junit.Test
import uniffi.kr_core.Trouble
import uniffi.kr_wire.Why

class RefusedAnswerTest {
    @Test
    fun every_refusal_stays_but_that_somebody_was_faster() {
        val settled = Why.entries.filter { refused(Trouble.Refused(it, "No.")).end == End.SETTLED }
        assertEquals(listOf(Why.ALREADY_ANSWERED), settled)
    }

    @Test
    fun a_refusal_that_stays_says_whole_sentences() {
        val words = "That didn't work. Answer it in Terminal."
        assertEquals(Outcome(words, End.REFUSED), refused(Trouble.Refused(Why.NOT_NOW, words)))
    }
}
