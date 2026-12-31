// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What an agent writes, as headings, lists, code and tables.

package to.kala.reach.ui.session

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFontFamilyResolver
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.MultiParagraphIntrinsics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.times
import kotlin.math.ceil
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.commonmark.ext.gfm.strikethrough.Strikethrough
import org.commonmark.ext.gfm.strikethrough.StrikethroughExtension
import org.commonmark.ext.gfm.tables.TableBlock
import org.commonmark.ext.gfm.tables.TableBody
import org.commonmark.ext.gfm.tables.TableCell
import org.commonmark.ext.gfm.tables.TableHead
import org.commonmark.ext.gfm.tables.TableRow
import org.commonmark.ext.gfm.tables.TablesExtension
import org.commonmark.node.BlockQuote
import org.commonmark.node.BulletList
import org.commonmark.node.Code
import org.commonmark.node.Emphasis
import org.commonmark.node.FencedCodeBlock
import org.commonmark.node.HardLineBreak
import org.commonmark.node.Heading
import org.commonmark.node.HtmlBlock
import org.commonmark.node.HtmlInline
import org.commonmark.node.IndentedCodeBlock
import org.commonmark.node.Link
import org.commonmark.node.LinkReferenceDefinition
import org.commonmark.node.ListBlock as ListNode
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.StrongEmphasis
import org.commonmark.node.Text as TextNode
import org.commonmark.node.ThematicBreak
import org.commonmark.parser.IncludeSourceSpans
import org.commonmark.parser.Parser
import to.kala.reach.R
import to.kala.reach.design.startBar
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.Mono
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.fadeEnd
import to.kala.reach.design.kala

private val parser: Parser = Parser.builder()
    .extensions(listOf(TablesExtension.create(), StrikethroughExtension.create()))
    .postProcessor(::markTasks)
    .includeSourceSpans(IncludeSourceSpans.BLOCKS)
    .build()

/** Knows for each word where it was written. */
private val exact: Parser = Parser.builder()
    .extensions(listOf(TablesExtension.create(), StrikethroughExtension.create()))
    .includeSourceSpans(IncludeSourceSpans.BLOCKS_AND_INLINES)
    .build()

/** The number of a list's line, and the line that opens or closes a block of code. Neither is a word of the text. */
private val NO_WORDS = Regex("""^[ >]*(\d+[.)] |(`{3,}|~{3,}) *[\w+#.-]*\s*$)""", RegexOption.MULTILINE)

/**
 * Whether the text still says all it said once it is set. Where a link leads, a definition, a backslash
 * or a cell too many would be gone, and what is allowed has to be there in full.
 */
internal fun losesNothing(text: String): Boolean {
    fun signs(words: String) = words.filter { it.isLetterOrDigit() || it in "/\\_" }
    val shown = StringBuilder()
    var patterns = false
    fun read(node: Node) {
        if (node is Emphasis || node is StrongEmphasis || node is Strikethrough) patterns = patterns || node.inPath(text)
        when (node) {
            is TextNode -> shown.append(node.literal)
            is Code -> shown.append(node.literal)
            is FencedCodeBlock -> shown.append(node.literal)
            is IndentedCodeBlock -> shown.append(node.literal)
            is HtmlInline -> shown.append(node.literal)
            is HtmlBlock -> shown.append(node.literal)
            else -> node.children().forEach(::read)
        }
    }
    read(exact.parse(text))
    return !patterns && signs(shown.toString()) == signs(text.replace(NO_WORDS, ""))
}

/** Its marks stand in a word or a path, as the stars that name many files at once do: those say something. */
private fun Node.inPath(text: String): Boolean {
    val first = sourceSpans.firstOrNull()?.inputIndex ?: return true
    val end = sourceSpans.last().let { it.inputIndex + it.length }
    val inside = text.substring(first, end).trim('*', '~', '_')
    val before = text.getOrNull(first - 1)
    val after = text.substring(end).trimStart('*')
    return before != null && (before.isLetterOrDigit() || before in "/\\") ||
        after.firstOrNull()?.let { it.isLetterOrDigit() || it in "/\\" || it in ".-" && after.getOrNull(1)?.isLetterOrDigit() == true } == true ||
        inside.firstOrNull()?.let { it in "./\\" } == true || inside.lastOrNull()?.let { it in "/\\" } == true
}

private fun Node.children(): Sequence<Node> = generateSequence(firstChild) { it.next }

/** Where the links lead that are told apart from their words, also in a quote or a list. */
private fun Node.leads(): Sequence<Pair<String, String>> = children().flatMap {
    if (it is LinkReferenceDefinition) sequenceOf(it.label to it.destination) else it.leads()
}

/** What a block was written as. */
private fun Node.source(text: String): String? {
    val first = sourceSpans.firstOrNull() ?: return null
    val last = sourceSpans.last()
    return text.substring(first.inputIndex, last.inputIndex + last.length)
}

/** The blocks of a text, and where its links lead. */
private fun read(text: String): Pair<List<Node>, List<Pair<String, String>>> {
    val document = parser.parse(text)
    // Where a link leads can stand further down than the link.
    val leads = document.leads().toList()
    // Each on its own: one that is kept would keep the whole text that it was read with.
    return document.children().toList().onEach { it.unlink() } to leads
}

/** Words that weren't said to the person, in a grey box: a shade back, and code and tables stand out of the grey. */
private val LocalQuiet = staticCompositionLocalOf { false }

/**
 * With [whole], code and tables wrap: what is there to be allowed must not run out of view at the side.
 * With [quiet], it is drawn as in a grey box, for words that weren't said to the person.
 */
@Composable
fun Markdown(
    text: String,
    modifier: Modifier = Modifier,
    whole: Boolean = false,
    quiet: Boolean = false,
    onLink: (String) -> Unit,
) {
    val (blocks, leads) = remember(text) { read(text) }
    CompositionLocalProvider(LocalQuiet provides quiet) {
        SelectionContainer {
            Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(Space.xs)) {
                for (node in blocks) {
                    // An answer grows at its end, many times a second: a block that reads as before stays
                    // the one that is drawn already.
                    Block(remember(node.source(text) ?: node, leads) { node }, whole, onLink)
                }
            }
        }
    }
}

/** Markdown of any length, which scrolls by itself. Only what is seen is drawn: some hundred blocks at once hold up the app. */
@Composable
fun LongMarkdown(text: String, modifier: Modifier = Modifier, onLink: (String) -> Unit) {
    val blocks by produceState(emptyList<Node>(), text) { value = withContext(Dispatchers.Default) { read(text).first } }
    LazyColumn(modifier, verticalArrangement = Arrangement.spacedBy(Space.xs)) {
        items(blocks) { SelectionContainer { Block(it, whole = false, onLink) } }
    }
}

@Composable
private fun Block(node: Node, whole: Boolean, onLink: (String) -> Unit) {
    val p = kala
    when (node) {
        is Paragraph -> Inline(node, Type.body, onLink)
        is Heading -> {
            val style = when (node.level) {
                1 -> Type.title
                2 -> Type.title.copy(fontSize = Type.body.fontSize * 1.18f)
                else -> Type.bodyStrong
            }
            Box(Modifier.padding(top = Space.xxs).semantics { heading() }) { Inline(node, style, onLink) }
        }
        is BulletList -> ListBlock(node, whole, onLink) { "•" }
        is OrderedList -> ListBlock(node, whole, onLink) { i -> "${(node.markerStartNumber ?: 1) + i}." }
        is FencedCodeBlock -> Source(node.literal, whole)
        is IndentedCodeBlock -> Source(node.literal, whole)
        is BlockQuote -> Column(
            Modifier.startBar(p.line).padding(start = 3.dp + Space.s),
            verticalArrangement = Arrangement.spacedBy(Space.xs),
        ) {
            for (child in node.children()) Block(child, whole, onLink)
        }
        is ThematicBreak -> HorizontalDivider(color = p.line)
        is TableBlock -> Table(node, whole, onLink)
        is HtmlBlock -> Text(node.literal.trim(), style = Type.monoSmall, color = p.inkSecond)
        else -> for (child in node.children()) Block(child, whole, onLink)
    }
}

@Composable
private fun ListBlock(list: Node, whole: Boolean, onLink: (String) -> Unit, mark: (Int) -> String) {
    Column(verticalArrangement = Arrangement.spacedBy(Space.xxs)) {
        list.children().filterIsInstance<ListItem>().forEachIndexed { i, item ->
            val task = item.firstChild as? Task
            // The box and the words are one thing to a screen reader, but not with a list of its own under them.
            val one = task != null && item.children().none { it is ListNode }
            Row(if (one) Modifier.semantics(mergeDescendants = true) {} else Modifier) {
                if (task != null) TaskBox(task.done)
                else Text(mark(i), Modifier.widthIn(min = 22.dp).padding(end = 4.dp), style = Type.body, color = kala.inkSecond)
                Column(verticalArrangement = Arrangement.spacedBy(Space.xxs)) {
                    for (child in item.children()) Block(child, whole, onLink)
                }
            }
        }
    }
}

/** An open or a ticked box in place of the bullet, in the middle of the first line. */
@Composable
private fun TaskBox(done: Boolean) {
    // What one line of words takes, which is less than the way from line to line.
    val line = with(LocalDensity.current) { rememberTextMeasurer().measure("x", Type.body).size.height.toDp() }
    Box(Modifier.widthIn(min = 22.dp).padding(end = 4.dp).height(line), contentAlignment = Alignment.CenterStart) {
        Icon(
            if (done) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
            stringResource(if (done) R.string.done else R.string.to_do),
            Modifier.size(line * 0.8f), tint = if (done) kala.ok else kala.inkThird,
        )
    }
}

@Composable
private fun Source(literal: String, whole: Boolean) {
    CodeBlock(Modifier.fillMaxWidth(), scroll = !whole) {
        Text(literal.trimEnd('\n'), style = Type.monoSmall, color = kala.blockText, softWrap = whole)
    }
}

@Composable
private fun Table(table: TableBlock, whole: Boolean, onLink: (String) -> Unit) {
    val p = kala
    val rows = table.children().flatMap { section ->
        val head = section is TableHead
        if (section is TableHead || section is TableBody) section.children().filterIsInstance<TableRow>().map { head to it }
        else emptySequence()
    }.toList()
    // What moves sideways has room for some 25 letters of code at any text size.
    val most = if (whole) 200.dp else with(LocalDensity.current) { Type.secondary.fontSize.toDp() } * 13.5f
    val words = widestWords(rows.map { it.second }, most)
    val shape = Modifier.clip(RoundedCornerShape(Radius.small)).background(if (LocalQuiet.current) p.ground else p.fill)
    if (whole) {
        BoxWithConstraints {
            // Somewhat smaller letters, if that keeps every word in one piece.
            val room = maxWidth - Space.s * (words.size + 2) - 1.dp * words.size
            val scale = (room / words.fold(1.dp) { all, one -> all + one }).coerceIn(0.7f, 1f)
            Column(shape.fillMaxWidth()) {
                Rows(rows, scale, onLink) { at -> Modifier.weight((words[at] * scale + Space.s).value) }
            }
        }
    } else {
        val across = rememberScrollState()
        Box(Modifier.fadeEnd(across).horizontalScroll(across)) {
            Column(shape.width(IntrinsicSize.Max)) {
                Rows(rows, 1f, onLink) { at -> Modifier.width((words[at] + Space.s).coerceAtLeast(140.dp)) }
            }
        }
    }
}

@Composable
private fun Rows(rows: List<Pair<Boolean, TableRow>>, scale: Float, onLink: (String) -> Unit, width: RowScope.(Int) -> Modifier) {
    for ((head, row) in rows) {
        val style = (if (head) Type.secondaryStrong else Type.secondary).let {
            // Through dp: with large text on, half the sp is more than half as wide.
            with(LocalDensity.current) {
                it.copy(fontSize = (it.fontSize.toDp() * scale).toSp(), lineHeight = (it.lineHeight.toDp() * scale).toSp())
            }
        }
        Row(Modifier.padding(horizontal = Space.s, vertical = 6.dp)) {
            row.cells().forEachIndexed { at, cell ->
                Box(width(at).padding(end = Space.s)) {
                    Inline(cell, style, onLink)
                }
            }
        }
        HorizontalDivider(color = kala.lineSoft)
    }
}

private fun TableRow.cells() = children().filterIsInstance<TableCell>()

/** How wide the widest word of each column is, in bold and code as drawn. One wider than [most], such as a path, may break. */
@Composable
private fun widestWords(rows: List<TableRow>, most: Dp): List<Dp> {
    val density = LocalDensity.current
    val fonts = LocalFontFamilyResolver.current
    val style = Type.secondaryStrong
    // A table grows many times a second while it is written, by its last cell alone.
    val known = remember(density, fonts) { HashMap<AnnotatedString, Float>() }
    return List(rows.maxOfOrNull { it.cells().count() } ?: 0) { at ->
        val wide = rows.mapNotNull { it.cells().elementAtOrNull(at) }.maxOf { cell ->
            val text = buildAnnotatedString { inline(cell, TextLinkStyles(), code(style), {}) }
            known.getOrPut(text) { MultiParagraphIntrinsics(text, style, emptyList(), density, fonts).minIntrinsicWidth }
        }
        with(density) { ceil(wide).toDp() }.coerceIn(20.dp, most)
    }
}

private fun code(style: TextStyle) = SpanStyle(fontFamily = Mono, fontSize = style.fontSize * 0.88f)

@Composable
private fun Inline(node: Node, style: TextStyle, onLink: (String) -> Unit) {
    val p = kala
    val link = TextLinkStyles(SpanStyle(color = p.sageText, textDecoration = TextDecoration.Underline))
    val quiet = LocalQuiet.current
    val text = buildAnnotatedString {
        inline(node, link, code(style).copy(background = if (quiet) p.ground else p.fill), onLink)
    }
    Text(text, style = style, color = if (quiet) p.inkSecond else p.ink)
}

/** A web address written out, or one on the machine itself without the http. */
private val ADDRESS = Regex(
    """https?://[^\s<>"'`]+|(?<![\w/.:@-])(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?]):\d{2,5}(?:[/?#][^\s<>"'`]*)?""",
    RegexOption.IGNORE_CASE,
)

/** Without the full stop, comma or bracket that only follows it in the sentence. */
private fun address(found: String): String {
    var end = found.length
    while (end > 0) {
        val last = found[end - 1]
        val closes = last == ')' && found.take(end).count { it == ')' } > found.take(end).count { it == '(' }
        if (last !in ".,;:!?]}*_" && !closes) break
        end--
    }
    return found.take(end)
}

private fun url(shown: String) =
    // Android knows a scheme only in small letters.
    if (shown.startsWith("http", ignoreCase = true)) shown.substringBefore(':').lowercase() + ":" + shown.substringAfter(':')
    else "http://$shown"

/** The web addresses in a line of plain text, where each is and what it opens. */
fun addresses(line: String): List<Pair<IntRange, String>> = ADDRESS.findAll(line).map {
    val shown = address(it.value)
    (it.range.first until it.range.first + shown.length) to url(shown)
}.toList()

/**
 * The web addresses of a screen row by row. A row whose line goes on is read with the next ones, so
 * that an address opens whole.
 */
fun addresses(rows: List<String>, wraps: Set<Int>): List<List<Pair<IntRange, String>>> {
    val found = List(rows.size) { mutableListOf<Pair<IntRange, String>>() }
    var first = 0
    while (first < rows.size) {
        var last = first
        while (last in wraps && last + 1 < rows.size) last++
        for ((at, url) in addresses(rows.subList(first, last + 1).joinToString(""))) {
            var start = 0
            for (row in first..last) {
                val end = start + rows[row].length
                if (at.first < end && at.last >= start) {
                    found[row] += (maxOf(at.first - start, 0) until minOf(at.last + 1, end) - start) to url
                }
                start = end
            }
        }
        first = last + 1
    }
    return found
}

private fun AnnotatedString.Builder.linked(shown: String, link: TextLinkStyles, onLink: (String) -> Unit) {
    val url = url(shown)
    withLink(LinkAnnotation.Clickable(url, link) { onLink(url) }) { append(shown) }
}

/** Plain text, with the addresses in it made tappable. */
private fun AnnotatedString.Builder.prose(text: String, link: TextLinkStyles, onLink: (String) -> Unit) {
    var at = 0
    for (match in ADDRESS.findAll(text)) {
        val shown = address(match.value)
        append(text.substring(at, match.range.first))
        linked(shown, link, onLink)
        at = match.range.first + shown.length
    }
    append(text.substring(at))
}

/** [inLink] inside a link, where text is left as it is. */
private fun AnnotatedString.Builder.inline(
    node: Node,
    link: TextLinkStyles,
    code: SpanStyle,
    onLink: (String) -> Unit,
    inLink: Boolean = false,
) {
    fun deeper(child: Node) = inline(child, link, code, onLink, inLink)
    for (child in node.children()) {
        when (child) {
            is TextNode -> if (inLink) append(child.literal) else prose(child.literal, link, onLink)
            // A new line in the agents' own terminals, too.
            is SoftLineBreak -> append('\n')
            is HardLineBreak -> append('\n')
            // Agents often put an address in code: that one is tappable too.
            is Code -> withStyle(code) {
                if (!inLink && ADDRESS.matches(child.literal)) linked(child.literal, link, onLink) else append(child.literal)
            }
            is Emphasis -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { deeper(child) }
            is StrongEmphasis -> withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { deeper(child) }
            is Strikethrough -> withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { deeper(child) }
            is Link -> {
                val url = child.destination
                withLink(LinkAnnotation.Clickable(url, link) { onLink(url) }) { inline(child, link, code, onLink, inLink = true) }
            }
            is HtmlInline -> append(child.literal)
            else -> deeper(child)
        }
    }
}
