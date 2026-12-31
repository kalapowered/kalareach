// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One session in a list: its signal, its name and folder, how it stands, and what it last said.

package to.kala.reach.ui.home

import to.kala.reach.ui.asks.wanted
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.Beam
import to.kala.reach.design.Signal
import to.kala.reach.design.SignalMark
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.design.washBrush
import to.kala.reach.model.Words
import to.kala.reach.model.isAgent
import to.kala.reach.model.needsYou
import uniffi.kr_wire.Ask
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.DetailIs
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.SessionState
import androidx.compose.foundation.layout.widthIn
import to.kala.reach.design.FolderText
import to.kala.reach.design.Beside
import to.kala.reach.design.lastPart
import to.kala.reach.design.widthOf
import androidx.compose.ui.platform.LocalDensity

val Session.signal: Signal
    get() = if (needsYou) Signal.NeedsYou else when (val s = state) {
        is SessionState.NeedsYou -> Signal.NeedsYou
        is SessionState.Working -> Signal.Working
        is SessionState.Finished -> if (s.failed) Signal.Failed else Signal.Finished
        is SessionState.Idle, is SessionState.Unknown -> Signal.Idle
    }

/** What tells sessions at rest apart: the command that ran last in a shell, the last words said to an agent. */
val Session.before: String?
    get() = when {
        detail.isBlank() -> null
        isAgent -> start(detail).takeIf { state is SessionState.Idle || state is SessionState.Finished }
        else -> detail.takeIf { state is SessionState.Idle }
    }

@Composable
fun SessionRow(
    session: Session,
    ask: Ask?,
    home: String,
    now: Long,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    faded: Boolean = false,
    selected: Boolean = false,
) {
    val p = kala
    val res = LocalContext.current.resources
    val needs = session.needsYou && !faded
    val words = if (faded) "" else Words.state(res, session, now)
    val away = stringResource(R.string.asleep)
    val before = session.before
    // What works says its last words, and what asks for a password, which has no card, says that.
    val says = session.line.isNotBlank() && (session.state is SessionState.Working || session.password != null)
    val oneLine = !needs && before == null && !says
    Row(
        modifier
            .fillMaxWidth()
            .background(if (selected) p.fill else p.ground)
            .then(if (needs) Modifier.background(washBrush()) else Modifier)
            .clickable(role = Role.Button, onClick = onClick)
            .heightIn(min = 64.dp)
            .padding(end = Space.s)
            .testTag("session-${session.id}"),
        verticalAlignment = if (oneLine) Alignment.CenterVertically else Alignment.Top,
    ) {
        Box(Modifier.width(Space.rowText + 8.dp).padding(top = if (oneLine) 0.dp else 12.dp), contentAlignment = Alignment.TopCenter) {
            if (needs) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    // The words beside the mark say it, so TalkBack hears it once.
                    SignalMark(Signal.NeedsYou, null)
                    Beam(Modifier.height(36.dp))
                }
            } else {
                // As high as the name's line, whatever size the person reads.
                val line = with(LocalDensity.current) { Type.bodyStrong.lineHeight.toDp() }
                Box(Modifier.height(line), contentAlignment = Alignment.Center) {
                    SignalMark(if (faded) Signal.Offline else session.signal, away.takeIf { faded })
                }
            }
        }
        Column(Modifier.weight(1f).padding(vertical = Space.s)) {
            val name = Words.name(res, session)
            val folder = Words.folder(session.folder, home)
            val nameWidth = widthOf(name, Type.bodyStrong)
            val folderLeast = widthOf(lastPart(folder), Type.monoSmall)
            val space = with(LocalDensity.current) { Space.xs.roundToPx() }
            Beside(
                firstNeeds = nameWidth + space + folderLeast,
                first = {
                    Beside(
                        atEnd = false, firstNeeds = nameWidth, secondNeeds = folderLeast,
                        first = {
                            Text(
                                name,
                                // Quieter while away, and still easy to read; the moon says why.
                                style = Type.bodyStrong, color = if (faded) p.inkSecond else p.ink,
                                maxLines = 2, overflow = TextOverflow.Ellipsis,
                            )
                        },
                        second = { FolderText(folder, Type.monoSmall, color = p.inkThird) },
                    )
                },
                second = {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            words,
                            style = if (needs) Type.footnoteStrong else Type.footnote,
                            color = if (needs) p.amberText else p.inkSecond,
                        )
                        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(20.dp), tint = p.inkThird)
                    }
                },
            )
            when {
                needs && ask != null -> {
                    Beside(
                        atEnd = false,
                        between = { Text(" · ", style = Type.secondary, color = p.inkSecond) },
                        first = {
                            Text(
                                askShort(ask), style = Type.secondary, color = p.inkSecond,
                                maxLines = 2, overflow = TextOverflow.Ellipsis,
                            )
                        },
                        second = {
                            Text(Words.span(res, now - ask.since.toLong()), style = Type.secondary, color = p.inkSecond)
                        },
                    )
                    val wants = ask.what as? AskWhat.Permission
                    if (!wants?.detail.isNullOrBlank()) {
                        val text = wants.detailIs == DetailIs.TEXT
                        Text(
                            // Of a plan its first line, without the sign of a heading.
                            start(wants.detail).let { if (text) it.trimStart('#', ' ') else it },
                            style = if (text) Type.secondary else Type.monoSmall, color = p.ink, maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                says -> Text(
                    session.line.trim(),
                    // What a command prints looks like that; what asks for a password reads as words.
                    style = if (session.kind == SessionKind.SHELL && session.password == null) Type.monoSmall else Type.secondary,
                    color = p.inkSecond, maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
                before != null && session.isAgent -> Text(
                    before, style = Type.secondary, color = p.inkSecond, maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
                // The end of a command often says which one it was, unless the computer has cut that off.
                before != null -> Text(
                    before, style = Type.monoSmall, color = p.inkThird, maxLines = 1,
                    overflow = if (before.endsWith('…')) TextOverflow.Ellipsis else TextOverflow.MiddleEllipsis,
                )
            }
        }
    }
}

/** The first line of what is asked, as much as a row could show: a screen reader reads out all it is given. */
internal fun start(detail: String): String {
    val all = detail.trim()
    val line = all.lineSequence().first().take(200)
    return if (line.length < all.length) line.trimEnd() + "…" else line
}

@Composable
private fun askShort(ask: Ask): String = when (val what = ask.what) {
    is AskWhat.Permission -> wanted(what.title, R.string.wants_to)
    is AskWhat.Question -> what.questions.firstOrNull()?.text.orEmpty()
    is AskWhat.InTerminal -> stringResource(R.string.asks_in_terminal)
    AskWhat.Unknown -> stringResource(R.string.needs_you)
}
