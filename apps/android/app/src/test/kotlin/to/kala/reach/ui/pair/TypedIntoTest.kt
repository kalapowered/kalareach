// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.pair

import org.junit.Assert.assertEquals
import org.junit.Test

class TypedIntoTest {
    @Test
    fun a_character_more_than_fits_begins_a_new_code() {
        assertEquals("1MvoTkt", typedInto("1MvoTk", "1MvoTkt"))
        assertEquals("1MvoTkt", typedInto("1MvoTktF", "1MvoTkt"))
        assertEquals("1", typedInto("1MvoTktF", "1MvoTktF1"))
        assertEquals("1MvoTktF", typedInto("1MvoTktF", "1MvoTktF "))
    }

    @Test
    fun a_whole_code_takes_the_place_of_what_was_typed() {
        assertEquals("1MvoTktF", typedInto("ab", "ab1MvoTktF"))
        assertEquals("1MvoTktF", typedInto("abcdefgh", "abcdefgh1Mvo-TktF"))
        assertEquals("1MvoTktF", typedInto("", "1Mvo TktF"))
    }
}
