// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Rows of a program's screen as a card shows them. Its addresses open, its text can be selected, and
// a row that is only a one-time code, as a sign-in shows it, is copied with one tap.

package to.kala.reach.ui.asks

import android.content.ClipData
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.roundToInt
import to.kala.reach.R
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.pressable
import to.kala.reach.ui.session.addresses

/** "ABCD-12345": two or three groups of capitals and digits. */
private val CODE = Regex("""[A-Z0-9]{4,8}(-[A-Z0-9]{4,8}){1,2}""")

/** The code, where a row is nothing else but it and the frame around it. */
internal fun oneTimeCode(row: String): String? =
    row.trim { it.isWhitespace() || it in "│┃║" }.takeIf(CODE::matches)

/**
 * [rows] in [color] (none: the block's own), with [quiet] for what is said beside a code. Rows that
 * follow each other stay one text, so that they can be selected together.
 */
@Composable
internal fun ScreenRows(
    rows: List<String>,
    style: TextStyle,
    quiet: Color,
    onLink: (String) -> Unit,
    modifier: Modifier = Modifier,
    color: Color = Color.Unspecified,
    softWrap: Boolean = true,
    mark: Int? = null,
    onMark: (Int) -> Unit = {},
) {
    // Where the marked row stands, for somebody who wants to open the rows there.
    val placed = Modifier.onPlaced { onMark(it.positionInParent().y.roundToInt()) }
    SelectionContainer {
        Column(modifier) {
            var from = 0
            rows.forEachIndexed { at, row ->
                val code = oneTimeCode(row)
                if (code == null && at != mark) return@forEachIndexed
                Lines(rows.subList(from, at), style, color, softWrap, onLink, if (from == mark) placed else Modifier)
                if (code != null) Code(code, style, color, quiet)
                from = if (code == null) at else at + 1
            }
            Lines(rows.subList(from, rows.size), style, color, softWrap, onLink, if (from == mark) placed else Modifier)
        }
    }
}

private val UNDERLINED = TextLinkStyles(SpanStyle(textDecoration = TextDecoration.Underline))

/** A row of the screen, with the addresses in it to tap. */
internal fun AnnotatedString.Builder.appendRow(row: String, onLink: (String) -> Unit) {
    var from = 0
    for ((where, url) in addresses(row)) {
        append(row.substring(from, where.first))
        withLink(LinkAnnotation.Clickable(url, UNDERLINED) { onLink(url) }) {
            append(row.substring(where.first, where.last + 1))
        }
        from = where.last + 1
    }
    append(row.substring(from))
}

@Composable
private fun Lines(
    rows: List<String>,
    style: TextStyle,
    color: Color,
    softWrap: Boolean,
    onLink: (String) -> Unit,
    modifier: Modifier,
) {
    if (rows.isEmpty()) return
    val text = buildAnnotatedString {
        rows.forEachIndexed { at, row ->
            if (at > 0) append('\n')
            appendRow(row, onLink)
        }
    }
    Text(text, modifier, style = style, color = color, softWrap = softWrap)
}

@Composable
private fun Code(code: String, style: TextStyle, color: Color, quiet: Color) {
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    var copied by remember(code) { mutableStateOf(false) }
    Row(
        Modifier
            .padding(vertical = Space.xxs)
            .clip(RoundedCornerShape(Radius.small))
            .background(quiet.copy(alpha = 0.16f))
            .pressable({
                scope.launch {
                    clipboard.setClipEntry(ClipEntry(ClipData.newPlainText("code", code)))
                    copied = true
                    delay(2000)
                    copied = false
                }
            })
            .heightIn(min = 48.dp)
            .padding(horizontal = Space.s),
        Arrangement.spacedBy(Space.s),
        Alignment.CenterVertically,
    ) {
        Text(code, style = style.copy(fontWeight = FontWeight.Bold), color = color, softWrap = false)
        Icon(Icons.Rounded.ContentCopy, null, Modifier.size(16.dp), quiet)
        Text(
            stringResource(if (copied) R.string.copied else R.string.copy),
            Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            style = Type.footnoteStrong, color = quiet,
        )
    }
}
