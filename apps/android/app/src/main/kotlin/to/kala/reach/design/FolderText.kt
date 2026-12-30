// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A folder on one line. Where it doesn't fit it loses whole folders from the front, so that the one
// it is stays readable.

package to.kala.reach.design

import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow

/** The least of a folder that is shown: its last part, after the mark for what was left out. */
fun lastPart(path: String): String {
    val at = path.indices.lastOrNull { it > 0 && (path[it] == '/' || path[it] == '\\') }
    return if (at == null) path else "…" + path.substring(at)
}

@Composable
fun FolderText(path: String, style: TextStyle, modifier: Modifier = Modifier, color: Color = Color.Unspecified) {
    val measurer = rememberTextMeasurer()
    BoxWithConstraints(modifier) {
        val room = constraints.maxWidth
        val shown = remember(path, style, room) {
            val cuts = path.indices.filter { it > 0 && (path[it] == '/' || path[it] == '\\') }
            (sequenceOf(path) + cuts.asSequence().map { "…" + path.substring(it) })
                .firstOrNull { measurer.measure(it, style, softWrap = false, maxLines = 1).size.width <= room }
                ?: path.substring((cuts.lastOrNull() ?: -1) + 1)
        }
        Text(shown, style = style, color = color, maxLines = 1, softWrap = false, overflow = TextOverflow.StartEllipsis)
    }
}
