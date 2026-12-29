// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.terminal

private const val ESCAPE = '\u001b'

/** How a paste ends, and how a reply to a program does. */
private const val PASTED = "\u001b[201~"
private val ENDS = listOf(PASTED, "\u001b\\", "\u0007")

/**
 * What the terminal view is about to send. Text that a keyboard or a screen reader puts in, a copied
 * one among it, comes as one piece and passes by the view's paste handling, so its control
 * characters are dropped here: only tabs and line ends stay. A sequence keeps the escape it starts
 * with and what ends it; a long paste comes in pieces, and the last one keeps the mark at its end.
 */
internal fun typed(bytes: ByteArray): ByteArray {
    // A key alone is one byte, and Alt with a key is two, the first of them the escape.
    if (bytes.size < 2 || bytes.size == 2 && bytes[0] == ESCAPE.code.toByte()) return bytes
    val text = String(bytes, Charsets.UTF_8)
    val start = if (text.startsWith(ESCAPE)) 1 else 0
    val end = ENDS.firstOrNull { text.endsWith(it) && (start == 1 || it == PASTED) }?.length ?: 0
    val middle = text.substring(start, maxOf(start, text.length - end))
    val clean = middle.filter { !it.isISOControl() || it in "\t\n\r" }
    return if (clean.length == middle.length) bytes else (text.take(start) + clean + text.takeLast(end)).toByteArray()
}
