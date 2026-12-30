// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.session

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LosesNothingTest {
    @Test
    fun a_plan_is_set_as_prose() {
        assertTrue(losesNothing("# Plan\n\n1. Edit `src/a_b.rs`\n2. Run **all** tests\n\n```sh\nrm -r /tmp/x\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n"))
    }

    @Test
    fun the_stars_of_a_path_are_no_marks() {
        for (line in listOf("Format **/*.rs and **/*.toml", "Remove src/*.rs, lib/*.rs", "*.rs,*.toml", "all of a/*.rs and b/*")) {
            assertFalse(line, losesNothing("Then\n$line"))
        }
        assertTrue(losesNothing("**Do it.** *Then* go on, **now**. (*Later*) ~~no~~\n- **a**: b"))
    }

    @Test
    fun what_would_hide_something_stays_as_it_came() {
        assertFalse(losesNothing("See\n[the page](https://example.com/run)"))
        assertFalse(losesNothing("Go on\n\n[x]: https://example.com/run"))
        assertFalse(losesNothing("Remove\nC:\\_old"))
        assertFalse(losesNothing("A plan\n\n``` rm -r /home\nls\n```"))
        assertFalse(losesNothing("| a |\n|---|\n| 1 | hidden |\n"))
        assertFalse(losesNothing("![shown](https://example.com/a.png)\nmore"))
    }
}
