// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.asks

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SeenTest {
    @Test
    fun allowWaitsForTheEndOfAChangeThatMustBeSeen() {
        assertFalse(seenEnough(command = true, change = false, seeFirst = true))
        assertTrue(seenEnough(command = true, change = true, seeFirst = true))
        // Any other change keeps Allow.
        assertTrue(seenEnough(command = true, change = false, seeFirst = false))
        // A command always has to be seen whole.
        assertFalse(seenEnough(command = false, change = true, seeFirst = false))
    }
}
