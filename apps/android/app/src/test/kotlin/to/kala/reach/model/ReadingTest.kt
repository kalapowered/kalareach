// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.model

import java.util.TimeZone
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.kr_wire.Item
import uniffi.kr_wire.RunState
import uniffi.kr_wire.What

/** Times are in minutes. */
class ReadingTest {
    private val times = RowTimes()

    private fun item(place: Int, at: Int, what: What = What.Wrote("words", false)) =
        Item("item-$place", 1uL, place.toULong(), (at * 60_000L).toULong(), what)

    private fun ran(took: Int?, state: RunState = RunState.GOOD) =
        What.Ran("Check", "", state, "", false, null, took?.let { (it * 60_000L).toULong() }, null, "")

    private fun said(queued: Boolean = false) = What.Said("Go on", emptyList(), queued, false)

    /** The time over the last of these, as it stands under the others. */
    private fun above(vararg items: Item, older: Boolean = false, since: Int? = null): Int? =
        above(items.toList(), items.lastIndex, older, since)

    private fun above(rows: List<Item>, n: Int, older: Boolean = false, since: Int? = null) =
        times.above(rows, n, older, since?.times(60_000L))?.div(60_000)?.toInt()

    @Test
    fun a_line_stands_where_other_ten_minutes_begin() {
        val (one, two, three) = listOf(item(1, 492), item(2, 499), item(3, 500))
        assertNull(above(one, two))
        assertEquals(500, above(one, two, three))
        // What is loaded over them changes nothing.
        assertNull(above(item(0, 300), one, two))
    }

    @Test
    fun the_first_row_has_one_once_nothing_is_before_it() {
        val row = item(5, 492)
        assertNull(above(row, older = true))
        assertEquals(492, above(row))
        assertEquals(480, above(item(3, 470), item(4, 480), older = true))
    }

    @Test
    fun a_line_that_stands_stays() {
        val before = item(1, 492)
        assertEquals(505, above(before, item(2, 505, ran(null, RunState.RUNNING))))
        assertEquals(505, above(before, item(2, 531, ran(null))))
        assertNull(above(before, item(3, 495, ran(null, RunState.RUNNING))))
        assertNull(above(before, item(3, 531, ran(null))))
    }

    @Test
    fun a_step_counts_from_its_beginning() {
        // An agent in the background that ended half an hour after the row below it came.
        val agent = item(2, 530, ran(took = 35))
        assertNull(above(item(1, 492), agent))
        assertNull(above(agent, item(3, 496)))
        // The row of what runs in a shell has the time of its last output.
        assertNull(above(item(1, 492), item(4, 530, ran(null, RunState.RUNNING)), since = 493))
    }

    @Test
    fun a_row_without_a_time_is_passed_over() {
        val stopped = item(2, 530, ran(null, RunState.STOPPED))
        assertNull(above(item(1, 492), stopped))
        assertNull(above(item(1, 492), stopped, item(3, 0), item(4, 498)))
        assertEquals(505, above(item(1, 492), stopped, item(5, 505)))
    }

    @Test
    fun what_changed_later_doesnt_say_so_above_what_came_before() {
        val list = item(2, 530, What.Todo(emptyList()))
        val rows = listOf(item(1, 492), list, item(3, 494), item(4, 503))
        assertNull(above(rows, 1))
        assertNull(above(rows, 2))
        assertEquals(503, above(rows, 3))
        // It came live, and changes afterwards.
        val live = item(5, 512, What.Todo(emptyList()))
        assertEquals(512, above(rows + live, 4))
        assertEquals(512, above(rows + item(5, 540, live.what) + item(6, 513), 4))
        assertNull(above(rows + item(5, 540, live.what) + item(6, 513), 5))
    }

    @Test
    fun a_clock_that_is_a_little_behind_is_no_other_time() {
        val rows = listOf(item(1, 485), item(2, 490), item(3, 489), item(4, 490), item(5, 489), item(6, 501), item(7, 300))
        assertEquals(listOf(485, 490, null, null, null, 501, 300), rows.indices.map { above(rows, it) })
        // The same from the end up, as they come into view.
        val fresh = RowTimes()
        val up = rows.indices.reversed().map { fresh.above(rows, it, older = false)?.div(60_000)?.toInt() }
        assertEquals(listOf(485, 490, null, null, null, 501, 300), up.reversed())
    }

    @Test
    fun a_message_that_waits_has_no_place_yet() {
        val waits = item(2, 505, said(queued = true))
        times.came(listOf(waits))
        assertNull(above(item(1, 492), waits))
        assertEquals(506, above(item(1, 492), waits, item(3, 506)))
        // Once it is sent, no line comes above it while the person looks on.
        assertNull(above(item(1, 492), item(2, 505, said())))
        assertEquals(505, above(item(1, 492), item(4, 505, said())))
    }

    @Test
    fun the_ten_minutes_are_those_of_the_clock_on_the_wall() {
        val zone = TimeZone.getDefault()
        try {
            // As in Nepal: it is 08:09 and 08:10 there.
            TimeZone.setDefault(TimeZone.getTimeZone("GMT+05:45"))
            assertEquals(145, above(item(1, 144), item(2, 145)))
            assertNull(above(item(3, 149), item(4, 150)))
        } finally {
            TimeZone.setDefault(zone)
        }
    }

    private val read = listOf(item(1, 470), item(2, 480))
    private val stopped = Stopped("item-2", 2uL, 480 * 60_000L, 487 * 60_000L)

    private fun next(vararg since: Item) = stopped.next(read + since)?.id

    @Test
    fun what_came_while_the_person_was_away_is_new() {
        assertNull(next())
        assertEquals("item-3", next(item(3, 490), item(4, 500)))
        // Their own words are no news to them.
        assertNull(next(item(3, 488, said())))
        assertEquals("item-4", next(item(3, 488, said()), item(4, 500)))
    }

    @Test
    fun a_record_that_is_read_back_is_not_new() {
        assertEquals("item-5", next(item(3, 100), item(4, 200), item(5, 490)))
        assertNull(next(item(3, 100), item(4, 200)))
        // A step of half an hour that is told once it has ended.
        assertEquals("item-3", next(item(3, 495, ran(took = 30))))
    }

    @Test
    fun it_is_known_whether_the_rows_reach_back_so_far() {
        assertTrue(stopped.isIn(read))
        assertTrue(stopped.isIn(listOf(item(2, 480), item(3, 490))))
        assertFalse(stopped.isIn(listOf(item(3, 490))))
        assertTrue(stopped.isIn(listOf(item(11, 470), item(12, 480).copy(id = "item-2"))))
    }

    @Test
    fun the_row_is_found_where_it_stands_now() {
        // Its number was given anew.
        val again = listOf(item(11, 470), item(12, 480).copy(id = "item-2"), item(13, 490))
        assertEquals("item-13", stopped.next(again)?.id)
        // It isn't here any more: the oldest that is newer.
        assertEquals("item-50", stopped.next(listOf(item(50, 500), item(51, 501)))?.id)
    }
}
