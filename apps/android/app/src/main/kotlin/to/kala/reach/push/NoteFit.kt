// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.push

/**
 * What a notification shows whole on a screen [width] dp wide with text [scale] times its size.
 * Android cuts off what is longer without a sign, and nobody should answer what they couldn't read.
 */
internal class NoteFit(private val width: Int, scale: Float) {
    /** About what a character takes across, in dp. */
    private val letter = 8 * scale

    /** Whether all of [text] shows in [lines] lines. */
    fun text(text: String, lines: Int): Boolean {
        // The card's width less its margins.
        val across = ((width - 124) / letter).toInt().coerceAtLeast(1)
        return text.split('\n').sumOf { (it.length + across - 1).coerceAtLeast(across) / across } <= lines
    }

    /**
     * Whether each of [names] is all there to be read on its button, [stacked] one under another or
     * side by side. The computer ends a name that it cut with an ellipsis.
     */
    fun buttons(names: List<String>, stacked: Boolean): Boolean {
        if (names.any { it.endsWith('…') }) return false
        return if (stacked) names.all { it.length * letter <= width - 72 }
        else names.map { it.length * letter + 24 }.sum() <= width - 32
    }

    /** Whether any two of [names] can stand side by side in a row, each read whole. */
    fun pairs(names: List<String>): Boolean = names.all { it.length * letter <= (width - 72) / 2 - 24 }
}
