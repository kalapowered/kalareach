// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.home

import org.junit.Assert.assertEquals
import org.junit.Test

class StartTest {
    @Test
    fun a_row_has_only_the_start_of_a_long_plan_as_its_text() {
        assertEquals("npm run migrate", start("npm run migrate\n"))
        assertEquals("# Move the shop…", start("\n# Move the shop \n\n" + "One more step.\n".repeat(400)))
        assertEquals("x".repeat(200) + "…", start("x".repeat(5_000)))
    }
}
