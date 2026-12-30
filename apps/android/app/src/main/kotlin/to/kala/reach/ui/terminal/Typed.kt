// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.terminal

import java.util.Arrays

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

/** The least a paste that comes back in pieces starts with: the view hands it over in far larger ones. */
private const val PIECE = 4096

/**
 * The pastes that the terminal view has yet to hand back, so that they aren't taken for a keyboard's
 * text: that would paste them again, without end. A long one comes back in pieces, which may cut a
 * letter in two, so they are compared as bytes.
 */
internal class Pastes {
    /** [whole] is what comes back, known from the first piece; [had] is how much of it has. */
    private class Due(val text: String, var whole: ByteArray? = null, var had: Int = 0)

    private val due = mutableListOf<Due>()

    fun expect(text: String) {
        due += Due(text)
    }

    /** Whether [piece] is the next of one of them as the view hands it over: as it is, or between the marks. */
    fun handsBack(piece: ByteArray): Boolean {
        val paste = due.firstOrNull { paste ->
            val whole = paste.whole
            if (whole != null) return@firstOrNull whole.goesOn(paste.had, piece)
            // The first piece is the whole of a short paste, or a good part of a long one.
            paste.whole = listOf(paste.text, "$PASTING${paste.text}$PASTED").map { it.toByteArray() }
                .firstOrNull { it.goesOn(0, piece) && (piece.size == it.size || piece.size >= PIECE) }
            paste.whole != null
        } ?: return false
        paste.had += piece.size
        if (paste.had == paste.whole?.size) due.remove(paste)
        return true
    }

    private fun ByteArray.goesOn(from: Int, piece: ByteArray) = piece.size <= size - from &&
        Arrays.equals(this, from, from + piece.size, piece, 0, piece.size)
}
