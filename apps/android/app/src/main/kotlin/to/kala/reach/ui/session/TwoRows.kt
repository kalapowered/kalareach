// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.session

import uniffi.kr_wire.PaletteCommand

/** The two rows of commands above the message field. Each keeps its row for as long as one of them is still there. */
internal class TwoRows {
    private val rows = HashMap<String, Int>()

    /** The first above, the second under it, and so on. What comes later makes no other change its row. */
    fun of(shown: List<PaletteCommand>): List<Int> {
        // Another program's commands start afresh, and so do all when a new one was placed among those that
        // stand there: the core does that until the first of them is used.
        val last = shown.indexOfLast { it.id in rows }
        if (last < 0 || shown.take(last).any { it.id !in rows && !passes(it) }) rows.clear()
        val so = IntArray(2)
        return shown.map { command ->
            // What will be gone again doesn't count, or the others would stand the wrong way round after it.
            rows.getOrPut(command.id) { if (so[0] <= so[1]) 0 else 1 }.also { if (!passes(command)) so[it]++ }
        }
    }

    /** It is offered for a moment only, and comes in front at any time. */
    private fun passes(command: PaletteCommand) = command.stops || command.id.endsWith("/save-open")

    fun clear() = rows.clear()
}
