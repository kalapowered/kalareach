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
    fun wide_characters_take_twice_the_room() {
        assertTrue(phone.pairs(listOf("abcdefghijklmnop", "no")))
        assertFalse(phone.pairs(listOf("変更をそのままにして続けるのはい", "no")))
        assertFalse(phone.text("設定".repeat(200), lines = 8))
    }

    @Test
    fun a_blank_choice_gets_no_button() {
        assertFalse(phone.buttons(listOf("Yes", " "), stacked = false))
    }

    @Test
    fun a_change_inside_the_folder_keeps_allow_where_only_its_start_shows() {
        val body = "Wants to change a file: tides/index.html\n200 lines added\nOnly the start is shown\n" +
            "+line\n".repeat(30)
        assertTrue(phone.allows(body, cutOk = true, lines = 8))
        assertFalse(phone.allows(body, cutOk = false, lines = 8))
    }

    @Test
    fun a_change_longer_than_what_shows_does_not_fit() {
        assertTrue(phone.text("Run: npm test", lines = 8))
        assertFalse(phone.text("Edit: src/main.rs\n" + "+line\n".repeat(31), lines = 8))
    }
}
