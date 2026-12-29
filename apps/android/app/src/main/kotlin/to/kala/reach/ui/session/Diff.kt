// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A change as a unified diff: what went in and what came out, with line numbers.

package to.kala.reach.ui.session

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala

private data class Line(val number: Int?, val mark: Char, val text: String)

private fun parse(diff: String): List<Line> {
    // Where the lines are in the file is known only from a hunk's header; without one, no numbers.
    var old: Int? = null
    var new: Int? = null
    val lines = mutableListOf<Line>()
    val all = diff.trimEnd('\n').split('\n')
    // A unified diff names its files before the first hunk of each. A change without hunks has
    // no such lines, and then "++count;" is a line that was added, not a name.
    var header = all.any { it.startsWith("@@") }
    for (raw in all) {
        when {
            raw.startsWith("diff ") -> header = true
            header && !raw.startsWith("@@") -> {}
            raw.startsWith("@@") -> {
                header = false
                val m = Regex("""@@ -(\d+)(?:,\d+)? \+(\d+)""").find(raw)
                old = m?.groupValues?.get(1)?.toIntOrNull()
                new = m?.groupValues?.get(2)?.toIntOrNull()
                if (lines.isNotEmpty()) lines.add(Line(null, '@', "⋯"))
            }
            raw.startsWith("+") -> {
                lines.add(Line(new, '+', raw.substring(1)))
                new = new?.inc()
            }
            raw.startsWith("-") -> {
                lines.add(Line(old, '-', raw.substring(1)))
                old = old?.inc()
            }
            else -> {
                lines.add(Line(new, ' ', raw.removePrefix(" ")))
                new = new?.inc()
                old = old?.inc()
            }
        }
    }
    return lines
}

@Composable
fun DiffView(diff: String, modifier: Modifier = Modifier) {
    val p = kala
    val lines = remember(diff) { parse(diff) }
    val numbered = lines.any { it.number != null }
    val added = p.ok.copy(alpha = 0.14f)
    val removed = p.danger.copy(alpha = 0.14f)
    Column(
        modifier
            .clip(RoundedCornerShape(Radius.small))
            .background(p.fill)
            .verticalScroll(rememberScrollState())
            .horizontalScroll(rememberScrollState())
            .padding(vertical = Space.xs),
    ) {
        Column(Modifier.width(IntrinsicSize.Max)) {
            for (line in lines) {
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
                    Text(
                        "${if (line.mark == '@') ' ' else line.mark} ${line.text}",
                        Modifier.padding(end = Space.m), style = Type.monoSmall,
                        color = if (line.mark == '@') p.inkThird else p.ink, softWrap = false,
                    )
                }
            }
        }
    }
}
