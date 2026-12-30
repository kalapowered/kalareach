// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ClockTest {
    private val day = 24 * 60 * 60 * 1000L
    private val now = 1_800_000_000_000L

    @Test
    fun a_note_stamped_days_before_google_took_it_names_a_clock_that_is_behind() {
        assertTrue(Notifications.stampedBehind(sent = now - 3 * day, handed = now, kept = 2 * day))
    }

    @Test
    fun a_note_that_google_kept_for_a_phone_that_was_off_names_no_clock() {
        assertFalse(Notifications.stampedBehind(sent = now - 3 * day, handed = now - 3 * day, kept = 2 * day))
    }

    @Test
    fun one_that_says_no_time_names_no_clock() {
        assertFalse(Notifications.stampedBehind(sent = 0, handed = now, kept = 2 * day))
        assertFalse(Notifications.stampedBehind(sent = now - 3 * day, handed = 0, kept = 2 * day))
    }
}
