// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.session

import org.junit.Assert.assertEquals
import org.junit.Test
import uniffi.kr_wire.Does
import uniffi.kr_wire.PaletteCommand

class TwoRowsTest {
    private fun command(id: String) = PaletteCommand("agent/$id", id, "", "", Does.Run, 0u)

    private val rows = TwoRows()

    private fun of(vararg ids: String) = rows.of(ids.map(::command))

    @Test
    fun what_goes_again_leaves_the_others_in_the_order_of_the_list() {
        assertEquals(listOf(0, 0, 1, 0, 1), of("stop", "model", "effort", "mode", "plan"))
        assertEquals(listOf(0, 1, 0, 1), of("model", "effort", "mode", "plan"))
        // And they stay where they are when it comes back.
        assertEquals(listOf(0, 0, 1, 0, 1), of("stop", "model", "effort", "mode", "plan"))
    }

    @Test
    fun another_programs_commands_start_afresh() {
        of("model", "effort")
        assertEquals(listOf(0, 1, 0), of("quit", "model", "effort"))
        assertEquals(listOf(0, 1), of("save", "find"))
    }
}
