// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A change as a unified diff: what went in and what came out, with line numbers.

package to.kala.reach.ui.session

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala

internal data class Line(val number: Int?, val mark: Char, val text: String, val goesOn: Boolean = false)

internal fun parse(diff: String, under: String): List<Line> {
    // Where the lines are in the file is known only from a hunk's header; without one, no numbers.
    var old: Int? = null
    var new: Int? = null
    val lines = mutableListOf<Line>()
    val all = diff.trimEnd('\n').split('\n')
    // A unified diff names its files before the first hunk of each. A change without hunks has
    // no such lines, and then "++count;" is a line that was added, not a name.
    val hunks = all.any { it.startsWith("@@") }
    var header = hunks
    // Git puts "a/" and "b/" before a file's old and new name.
    val git = all.any { it.startsWith("diff --git ") }
    // The lines that the hunk still has on each side, by its header.
    var left = 0
    var right = 0
    // The file that the next hunk is of, and the one last named above a hunk.
    var file: String? = null
    var named: String? = null
    for ((i, raw) in all.withIndex()) {
        when {
            raw.startsWith("diff ") -> header = true
            header && !raw.startsWith("@@") -> if (raw.startsWith("--- ")) {
                file = raw.substring(4).takeIf { it != "/dev/null" }?.let { if (git) it.removePrefix("a/") else it }
            } else if (raw.startsWith("+++ ")) {
                val name = raw.substring(4).let { if (git) it.removePrefix("b/") else it }
                // A file that is moved has two names.
                if (name != "/dev/null") file = file?.takeIf { it != name }?.let { "$it -> $name" } ?: name
            } else if (raw.startsWith("+") || raw.startsWith("-")) {
                // A hunk that says it has less than it does: nothing that is changed is left out.
                lines.add(Line(null, raw[0], raw.substring(1)))
            }
            raw.startsWith("@@") -> {
                header = false
                val m = Regex("""@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))?""").find(raw)
                old = m?.groupValues?.get(1)?.toIntOrNull()
                new = m?.groupValues?.get(3)?.toIntOrNull()
                left = m?.let { it.groupValues[2].toIntOrNull() ?: 1 } ?: Int.MAX_VALUE
                right = m?.let { it.groupValues[4].toIntOrNull() ?: 1 } ?: Int.MAX_VALUE
                if (file != named) lines.add(Line(null, 'f', file.orEmpty()))
                else if (lines.isNotEmpty()) lines.add(Line(null, '@', "⋯"))
                named = file
            }
            // The next file of a change may begin with a line of its own, underlined.
            hunks && left <= 0 && right <= 0 && raw.startsWith("Index: ") &&
                all.getOrNull(i + 1)?.startsWith("====") == true -> header = true
            // The next file of a change that has no "diff" line: its two names, after the hunk.
            hunks && left <= 0 && right <= 0 && raw.startsWith("--- ") &&
                all.getOrNull(i + 1)?.startsWith("+++ ") == true -> {
                    header = true
                    file = raw.substring(4).takeIf { it != "/dev/null" }
                }
            raw.startsWith("+") -> {
                lines.add(Line(new, '+', raw.substring(1)))
                new = new?.inc()
                right--
            }
            raw.startsWith("-") -> {
                lines.add(Line(old, '-', raw.substring(1)))
                old = old?.inc()
                left--
            }
            else -> {
                lines.add(Line(new, ' ', raw.removePrefix(" ")))
                new = new?.inc()
                old = old?.inc()
                left--
                right--
            }
        }
    }
    // A single file that stands above the change already isn't named a second time.
    val files = lines.filter { it.mark == 'f' }
    // Alone it is all there is of an empty file, and then it is what has to be seen.
    if (files.size == 1 && lines.size > 1 && names(under, files[0].text)) lines.removeAll { it.mark == 'f' }
    return lines
}

/** Whether the words name this file, whole or by the end of its path: "a.rs" isn't named by "data.rs". */
private fun names(words: String, file: String): Boolean {
    val at = words.indexOf(file)
    if (at < 0) return false
    val before = words.getOrNull(at - 1)
    val after = words.getOrNull(at + file.length)
    return (before == null || before.isWhitespace() || before in "/\\") && (after == null || after.isWhitespace())
}

/** As much of a line as is drawn in one piece. */
private const val PIECE = 1_000

/** A line of a whole file, as in built code, goes on in pieces: drawn at once it stops the app. */
private fun pieces(line: Line): List<Line> {
    if (line.text.length <= PIECE) return listOf(line)
    val pieces = mutableListOf<Line>()
    var at = 0
    while (at < line.text.length) {
        var end = minOf(at + PIECE, line.text.length)
        if (end < line.text.length && line.text[end - 1].isHighSurrogate()) end--
        pieces.add(line.copy(number = line.number.takeIf { at == 0 }, text = line.text.substring(at, end), goesOn = at > 0))
        at = end
    }
    return pieces
}

/** The last line has been laid out in view, down to its end. */
val LazyListState.reachedEnd get() = layoutInfo.totalItemsCount > 0 && !canScrollForward

@Composable
fun DiffView(diff: String, under: String, modifier: Modifier = Modifier, down: LazyListState = rememberLazyListState()) {
    val p = kala
    // A change that holds only names, as of a mode or of an empty file, shows them as they came.
    val lines = remember(diff, under) {
        parse(diff, under).ifEmpty { diff.lines().map { Line(null, ' ', it) } }.flatMap(::pieces)
    }
    val numbered = lines.any { it.number != null }
    val added = p.ok.copy(alpha = 0.14f)
    val removed = p.danger.copy(alpha = 0.14f)
    // Long lines wrap: nothing of a change is off to the side, where nobody would look. Only what is
    // in view is made: a change may have thousands of lines.
    LazyColumn(
        modifier.clip(RoundedCornerShape(Radius.small)).background(p.fill), down,
        contentPadding = PaddingValues(vertical = Space.xs),
    ) {
        items(lines) { line ->
            if (line.mark == 'f') {
                Text(
                    line.text, Modifier.fillMaxWidth().padding(horizontal = Space.s, vertical = Space.xxs),
                    style = Type.monoSmall, color = p.ink, fontWeight = FontWeight.Bold,
                )
                return@items
            }
            Row(
                Modifier.fillMaxWidth().background(
                    when (line.mark) {
                        '+' -> added
                        '-' -> removed
                        else -> Color.Transparent
                    }),
            ) {
                if (numbered) {
                    Text(
                        line.number?.toString().orEmpty(),
                        Modifier.widthIn(min = 34.dp).padding(horizontal = Space.xs),
                        style = Type.monoSmall, color = p.inkSecond, textAlign = TextAlign.End,
                    )
                } else {
                    Spacer(Modifier.width(Space.s))
                }
                val ink = if (line.mark == '@') p.inkThird else p.ink
                // The mark stands apart, so that a wrapped line goes on under its own words.
                Text(if (line.mark == '@' || line.goesOn) "  " else "${line.mark} ", style = Type.monoSmall, color = ink)
                Text(line.text, Modifier.weight(1f).padding(end = Space.s), style = Type.monoSmall, color = ink)
            }
        }
    }
}
