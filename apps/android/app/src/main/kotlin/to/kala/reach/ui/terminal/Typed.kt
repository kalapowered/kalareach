// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.terminal

private const val ESCAPE = '\u001b'

/** How a paste starts. */
private const val PASTING = "\u001b[200~"
/** How a paste ends, and how a reply to a program does. */
private const val PASTED = "\u001b[201~"
private val ENDS = listOf(PASTED, "\u001b\\", "\u0007")

private val CSI_U = Regex("\u001b\\[(\\d{1,3});([5-8])u")

/**
 * The terminal library writes Ctrl with some keys as a `CSI u` sequence, whether or not the program
 * asked for that. Shells and editors expect the byte a terminal has always sent: Ctrl+[ is Esc,
 * Ctrl+M is Enter, Ctrl+/ undoes. With Alt the byte comes after an escape.
 */
internal fun legacy(bytes: ByteArray): ByteArray {
    if (bytes.size < 6 || bytes[0] != ESCAPE.code.toByte() || bytes.last() != 'u'.code.toByte()) return bytes
    val (key, modifiers) = CSI_U.matchEntire(String(bytes, Charsets.UTF_8))?.destructured ?: return bytes
    val byte = when (val code = key.toInt()) {
        9, 13, 27 -> code
        127 -> 8
        ' '.code, '2'.code, '@'.code -> 0
        '6'.code -> 30
        '/'.code -> 31
        '?'.code -> 127
        '['.code -> 27
        'i'.code, 'j'.code, 'm'.code, 'I'.code, 'J'.code, 'M'.code -> code and 0x1f
        else -> return bytes
    }.toByte()
    val alt = (modifiers.toInt() - 1) and 2 != 0
    return if (alt) byteArrayOf(ESCAPE.code.toByte(), byte) else byteArrayOf(byte)
}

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

/** Whether text would run something if it were typed as it is: it has a line end, and more than that. */
internal fun runsLines(text: String) = text.any { it == '\r' || it == '\n' } && text.any { !it.isISOControl() }

/** The pastes that the terminal view has yet to hand back, so that they aren't taken for a keyboard's text. */
internal class Pastes {
    private val due = mutableListOf<String>()

    fun expect(text: String) {
        due += text
    }

    /** Whether [piece] is one of them as the view hands it over: as it is, or between the marks. */
    fun handsBack(piece: String) = due.indexOfFirst { piece == it || piece == "$PASTING$it$PASTED" }
        .also { if (it >= 0) due.removeAt(it) } >= 0
}
