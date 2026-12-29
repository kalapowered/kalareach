// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.terminal

/**
 * What the terminal view is about to send. Text that a keyboard or a screen reader puts in, a copied
 * one among it, comes as one piece and passes by the view's paste handling, so its control
 * characters are dropped here: only tabs and line ends stay. A key alone is one byte; the escape
 * that starts a key's sequence, a paste's brackets or a reply to the program stays.
 */
internal fun typed(bytes: ByteArray): ByteArray {
    if (bytes.size < 2) return bytes
    val text = String(bytes, Charsets.UTF_8)
    val escaped = text[0] == '\u001b'
    val clean = text.filter { !it.isISOControl() || it in "\t\n\r" || escaped && it in "\u001b\u0007" }
    return if (clean.length == text.length) bytes else clean.toByteArray()
}
