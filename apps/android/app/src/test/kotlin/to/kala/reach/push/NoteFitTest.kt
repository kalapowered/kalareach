// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.push

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** A notification offers an answer only where what it answers, and the answer, can be read whole. */
class NoteFitTest {
    private val phone = NoteFit(width = 411, scale = 1f)

    @Test
    fun a_choice_that_the_computer_cut_gets_no_button() {
        assertTrue(phone.buttons(listOf("Yes", "No"), stacked = false))
        assertFalse(phone.buttons(listOf("Yes, and don't ask again for comma…", "No"), stacked = false))
        assertFalse(phone.buttons(listOf("Opus", "Son…", "Haiku", "Default"), stacked = true))
    }

    @Test
    fun a_choice_that_the_screen_would_cut_gets_no_button() {
        val long = "Keep the change and run the tests again before you go on"
        assertFalse(phone.buttons(listOf(long, "No"), stacked = true))
        assertFalse(phone.buttons(listOf("Yes, this once", "Yes, for this session", "No, stop here"), stacked = false))
        assertFalse(NoteFit(width = 411, scale = 2f).buttons(listOf("Yes, for this session", "No"), stacked = false))
    }

    @Test
    fun short_choices_stand_two_to_a_row() {
        assertTrue(phone.pairs(listOf("Opus", "Sonnet", "Haiku", "Default")))
        assertFalse(phone.pairs(listOf("Opus", "The one that was used before", "Haiku")))
    }

    @Test
    fun a_change_longer_than_what_shows_does_not_fit() {
        assertTrue(phone.text("Run: npm test", lines = 8))
        assertFalse(phone.text("Edit: src/main.rs\n" + "+line\n".repeat(31), lines = 8))
    }
}
