// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.session

import org.commonmark.node.BulletList
import org.commonmark.node.CustomBlock
import org.commonmark.node.Node
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.Text

/** The first thing in a point of a list that is a task: its box. */
internal class Task(val done: Boolean) : CustomBlock()

/** A box with nothing behind it is one too, or it would show as signs while the rest is still being written. */
private val BOX = Regex("""^\[([ xX])](\s+|$)""")

/**
 * Turns "[ ]" and "[x]" at the start of a point into its box. In a numbered list they stay as they are:
 * there the number says something, and a box would take its place.
 */
internal fun markTasks(node: Node): Node {
    var child = node.firstChild
    while (child != null) {
        if (node.parent is BulletList && child === node.firstChild && child is Paragraph) mark(child)
        markTasks(child)
        child = child.next
    }
    return node
}

private fun mark(words: Paragraph) {
    val text = words.firstChild as? Text ?: return
    val box = BOX.find(text.literal) ?: return
    // "[x]" right before other words in bold or in code is no box.
    val next = text.next
    if (box.groupValues[2].isEmpty() && next != null && next !is SoftLineBreak) return
    if (next is SoftLineBreak && box.range.last == text.literal.lastIndex) next.unlink()
    words.insertBefore(Task(box.groupValues[1] != " "))
    text.literal = text.literal.substring(box.range.last + 1)
}
