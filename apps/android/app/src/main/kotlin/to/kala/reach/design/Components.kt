// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The parts every screen is made of.

package to.kala.reach.design

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.focusable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.text.modifiers.TextAutoSizeLayoutScope
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetState
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import to.kala.reach.R
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** Press feedback at once: the thing gives a little under the finger. */
@Composable
fun Modifier.pressable(
    onClick: () -> Unit,
    enabled: Boolean = true,
    role: Role = Role.Button,
    label: String? = null,
    onLongClick: (() -> Unit)? = null,
    scale: Float = 0.97f,
): Modifier {
    val source = remember { MutableInteractionSource() }
    val down by source.collectIsPressedAsState()
    val reduced = LocalReducedMotion.current
    val size by animateFloatAsState(
        if (down && !reduced) scale else 1f, tween(Motion.PRESS_MS, easing = Motion.out), label = "press")
    @OptIn(ExperimentalFoundationApi::class)
    return this
        .graphicsLayer {
            scaleX = size
            scaleY = size
        }
        .combinedClickable(
            interactionSource = source,
            indication = ripple(),
            enabled = enabled,
            role = role,
            onClickLabel = label,
            onLongClick = onLongClick,
            onClick = onClick,
        )
}

enum class ButtonKind { Primary, Quiet, Plain, Danger }

/**
 * A label as large as the person's text setting asks for, made smaller only as far as it takes to
 * break no word in the middle.
 */
private data class WholeWords(val most: TextUnit, val least: TextUnit = 10.sp) : TextAutoSize {
    override fun TextAutoSizeLayoutScope.getFontSize(constraints: Constraints, text: AnnotatedString): TextUnit {
        var size = most
        while (size.value > least.value) {
            val laid = performLayout(constraints, text, size)
            val broken = (0 until laid.lineCount - 1).any { line ->
                val end = laid.getLineEnd(line)
                end in 1..<text.length && text[end - 1].isLetterOrDigit() && text[end].isLetterOrDigit()
            }
            if (!broken && !laid.hasVisualOverflow) return size
            size = (size.value - 1).sp
        }
        // No size keeps every word whole, so small letters would help nobody, unless it doesn't fit.
        return if (performLayout(constraints, text, most).hasVisualOverflow) least else most
    }
}

@Composable
fun KalaButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    kind: ButtonKind = ButtonKind.Primary,
    icon: ImageVector? = null,
    enabled: Boolean = true,
    height: Dp = 54.dp,
    style: TextStyle = Type.bodyStrong,
    busy: Boolean = false,
    // What the button runs, in small below its words.
    note: String? = null,
    // It opens a list: the sign that says so, after its words.
    after: ImageVector? = null,
) {
    val p = kala
    val (ground, ink) = when (kind) {
        ButtonKind.Primary -> if (enabled) p.sage to p.onSage else p.fillStrong to p.inkThird
        ButtonKind.Quiet -> p.fillStrong to (if (enabled) p.ink else p.inkThird)
        ButtonKind.Plain -> Color.Transparent to (if (enabled) p.sageText else p.inkThird)
        ButtonKind.Danger -> p.fill to p.danger
    }
    Row(
        modifier
            .clip(CircleShape)
            .background(ground)
            .pressable(onClick, enabled = enabled)
            .heightIn(min = height)
            .padding(horizontal = Space.m, vertical = Space.xs),
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (busy) {
            SignalMark(Signal.Working, stringResource(R.string.sending))
            Spacer(Modifier.width(Space.xs))
        } else if (icon != null) {
            Icon(icon, null, Modifier.size(20.dp), tint = ink)
            Spacer(Modifier.width(Space.xs))
        }
        if (note == null) {
            Text(text, style = style, color = ink, textAlign = TextAlign.Center, autoSize = WholeWords(style.fontSize))
        } else {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text(text, style = style, color = ink, textAlign = TextAlign.Center, autoSize = WholeWords(style.fontSize))
                Text(note, style = Type.monoSmall, color = p.inkThird, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
        if (after != null) {
            Spacer(Modifier.width(4.dp))
            Icon(after, null, Modifier.size(18.dp), tint = p.inkThird)
        }
    }
}

/** A short word that does something: 48 dp tall wherever it is. */
@Composable
fun TextAction(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    color: Color = kala.sageText,
    icon: ImageVector? = null,
    style: TextStyle = Type.secondaryStrong,
    enabled: Boolean = true,
) {
    Row(
        modifier
            .clip(RoundedCornerShape(Radius.small))
            .pressable(onClick, enabled = enabled)
            .heightIn(min = TouchTarget)
            .widthIn(min = TouchTarget)
            .padding(horizontal = Space.xs),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.Center,
    ) {
        if (icon != null) {
            Icon(icon, null, Modifier.size(18.dp), tint = color)
            Spacer(Modifier.width(Space.xxs))
        }
        Text(text, style = style, color = color, autoSize = WholeWords(style.fontSize))
    }
}

/** A round 48 dp button with one picture, and a name for TalkBack. */
@Composable
fun IconAction(
    icon: ImageVector,
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    tint: Color = kala.ink,
    ground: Color = Color.Transparent,
    size: Dp = TouchTarget,
    iconSize: Dp = 22.dp,
    enabled: Boolean = true,
) {
    Box(
        modifier
            .size(size)
            .clip(CircleShape)
            .background(ground)
            .pressable(onClick, enabled = enabled, label = label, scale = 0.92f),
        contentAlignment = Alignment.Center,
    ) {
        Icon(icon, label, Modifier.size(iconSize), tint = if (enabled) tint else kala.inkThird)
    }
}

/** A dark block of code or a command. */
@Composable
fun CodeBlock(
    modifier: Modifier = Modifier,
    scroll: Boolean = true,
    /** On all that stands in the block, its margins too: so a scroll takes a finger there as well. */
    inside: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val p = kala
    // What goes on past the right edge fades there, so that nobody takes the cut line for all of it.
    val across = rememberScrollState()
    Box(
        modifier
            .clip(RoundedCornerShape(Radius.block))
            .background(p.block)
            .then(inside)
            .padding(vertical = Space.s),
    ) {
        Box(
            (if (scroll) Modifier.fadeEnd(across).horizontalScroll(across) else Modifier)
                .padding(horizontal = Space.m),
        ) {
            CompositionLocalProvider(LocalContentColor provides p.blockText, content = content)
        }
    }
}

/** A small word over a group. */
@Composable
fun SectionLabel(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        modifier
            .padding(start = Space.page, end = Space.page, top = Space.l, bottom = Space.xs)
            .semantics { heading() },
        style = Type.footnoteStrong,
        color = kala.inkThird,
    )
}

/** The pill switch between two views of one thing. */
@Composable
fun Segmented(options: List<String>, selected: Int, onSelect: (Int) -> Unit, modifier: Modifier = Modifier) {
    val p = kala
    Row(
        modifier
            .clip(CircleShape)
            .background(p.fill)
            .padding(3.dp),
    ) {
        options.forEachIndexed { i, name ->
            val on = i == selected
            Box(
                Modifier
                    // The names share the width by their length when they are too wide for it.
                    .weight(name.length.toFloat(), fill = false)
                    .clip(CircleShape)
                    .background(if (on) p.segmentOn else Color.Transparent)
                    .selectable(on, role = Role.Tab) { onSelect(i) }
                    // 40 dp to look at, with the rim; a finger still has 48.
                    .heightIn(min = 34.dp)
                    .padding(horizontal = Space.s),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    name, style = Type.footnoteStrong, color = if (on) p.ink else p.inkSecond, maxLines = 1,
                    autoSize = WholeWords(Type.footnoteStrong.fontSize),
                )
            }
        }
    }
}

/** A pill in a row of commands: 48 dp to the finger. */
@Composable
fun Chip(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    icon: ImageVector? = null,
    tinted: Boolean = false,
    mono: Boolean = false,
    onLongClick: (() -> Unit)? = null,
    enabled: Boolean = true,
    busy: Boolean = false,
) {
    val p = kala
    Box(modifier.heightIn(min = TouchTarget), contentAlignment = Alignment.Center) {
        Row(
            Modifier
                .clip(CircleShape)
                .background(if (tinted) p.sageTint else p.fill)
                .pressable(onClick, enabled = enabled, onLongClick = onLongClick)
                .heightIn(min = 40.dp)
                .padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            val ink = if (!enabled) p.inkThird else if (tinted) p.sageText else p.ink
            if (busy) {
                SignalMark(Signal.Working, stringResource(R.string.sending))
                Spacer(Modifier.width(6.dp))
            } else if (icon != null) {
                Icon(icon, null, Modifier.size(16.dp), tint = ink)
                Spacer(Modifier.width(6.dp))
            }
            Text(
                text,
                style = if (mono) Type.monoSmall else Type.footnoteStrong,
                color = ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.widthIn(max = 220.dp),
            )
        }
    }
}

/** A row of a list: words on the left, something on the right. */
@Composable
fun PlainRow(
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)? = null,
    trailing: (@Composable RowScope.() -> Unit)? = null,
    content: @Composable () -> Unit,
) {
    Row(
        modifier
            .fillMaxWidth()
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .heightIn(min = 56.dp)
            .padding(horizontal = Space.page, vertical = Space.xs),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.weight(1f)) { content() }
        if (trailing != null) {
            Spacer(Modifier.width(Space.s))
            trailing()
        }
    }
}

@Composable
fun TitleAndNote(title: String, note: String?, titleColor: Color = kala.ink, mono: Boolean = false) {
    Column {
        Text(title, style = if (mono) Type.mono else Type.body, color = titleColor)
        if (note != null) Text(note, style = Type.footnote, color = kala.inkThird)
    }
}

/** A setting that is on or off. The whole row switches it, and TalkBack reads it as one. */
@Composable
fun SwitchRow(title: String, note: String?, on: Boolean, change: (Boolean) -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(on, role = Role.Switch, onValueChange = change)
            .heightIn(min = 56.dp)
            .padding(horizontal = Space.page, vertical = Space.xs),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(Space.m),
    ) {
        Box(Modifier.weight(1f)) { TitleAndNote(title, note) }
        // Off must not look out of use: the thumb and edge in ink, not in the lines' faint grey.
        Switch(on, null, colors = SwitchDefaults.colors(uncheckedThumbColor = kala.inkThird, uncheckedBorderColor = kala.inkThird))
    }
}

/** Stands in what lies over a page: a tap on a notification closes it, as the page is what it opened. */
@Composable
fun MakesWay(close: () -> Unit) {
    val arrival = LocalArrival.current
    // Saved, as Android can end the app while it is away, and the tap that brings this back comes first.
    val opened = rememberSaveable { arrival }
    LaunchedEffect(arrival) { if (arrival > opened) close() }
}

/** When a notification was tapped last, in milliseconds. */
val LocalArrival = compositionLocalOf { 0L }

/**
 * A sheet from the bottom with a plain handle. The sheet itself takes the focus as it opens, so that
 * neither the handle nor a button looks picked out; a keyboard's Tab moves on from there. One that
 * [stays] is not closed by a tap on a notification, as to close it would be an answer.
 */
@Composable
fun KalaSheet(
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
    state: SheetState = rememberModalBottomSheetState(),
    wash: Brush? = null,
    stays: Boolean = false,
    content: @Composable ColumnScope.() -> Unit,
) {
    val p = kala
    if (!stays) MakesWay(onDismiss)
    val own = remember { FocusRequester() }
    ModalBottomSheet(
        onDismissRequest = onDismiss, sheetState = state, containerColor = p.sheet, dragHandle = null,
        modifier = modifier,
    ) {
        Column((if (wash != null) Modifier.background(wash) else Modifier).focusRequester(own).focusable()) {
            Box(
                Modifier.align(Alignment.CenterHorizontally).padding(top = Space.s, bottom = Space.m)
                    .size(36.dp, 4.dp).clip(CircleShape)
                    // Of the ink, so that it is seen on the amber of a question too.
                    .background(p.ink.copy(alpha = 0.22f)),
            )
            content()
        }
        LaunchedEffect(Unit) { runCatching { own.requestFocus() } }
    }
}
