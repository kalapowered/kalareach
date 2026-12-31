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
        return text.split('\n').sumOf { (cells(it) + across - 1).coerceAtLeast(across) / across } <= lines
    }

    /**
     * Whether Allow may stand under [body]: all of it shows, or the computer says that the start of it
     * is enough ([cutOk]): which files, how much, and that there is more.
     */
    fun allows(body: String, cutOk: Boolean, lines: Int): Boolean =
        text(if (cutOk) body.lineSequence().take(3).joinToString("\n") else body, lines)

    /**
     * Whether each of [names] is all there to be read on its button, [stacked] one under another or
     * side by side. The computer ends a name that it cut with an ellipsis.
     */
    fun buttons(names: List<String>, stacked: Boolean): Boolean {
        if (names.any { it.isBlank() || it.endsWith('…') }) return false
        return if (stacked) names.all { cells(it) * letter <= width - 72 }
        else names.map { cells(it) * letter + 24 }.sum() <= width - 32
    }

    /** Whether any two of [names] can stand side by side in a row, each read whole. */
    fun pairs(names: List<String>): Boolean = names.all { cells(it) * letter <= (width - 72) / 2 - 24 }

    /** Whether a button of a row has the height for a second, small line under its name. */
    val twoLines = scale <= 1.2f

    /** Characters as wide as they are drawn: a Chinese or Japanese one, an emoji, M or W takes two. */
    private fun cells(text: String): Int =
        text.length + text.count { it >= '\u2E80' || it in '\u1100'..'\u115F' || it in "MW@%" }
}
