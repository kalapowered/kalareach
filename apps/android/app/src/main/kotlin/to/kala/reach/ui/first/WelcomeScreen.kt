// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Nothing paired yet: what this is, the line to run, and two ways to pair.

package to.kala.reach.ui.first

import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Dp
import to.kala.reach.design.TouchTarget
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Box
import android.content.ClipData
import android.content.Context
import android.content.Intent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Share
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.LineBreak
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.brand.Brand
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.CodeBlock
import to.kala.reach.design.DoorScene
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.Wordmark
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go

/** Below this the picture would be a smudge, so it goes. */
private val LeastScene = 72.dp

/** On a phone this low, both steps are in view only if the two quieter ways share a line. */
private val LowPhone = 640.dp

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun WelcomeScreen(model: AppModel) {
    val p = kala
    BoxWithConstraints(Modifier.fillMaxSize().safeDrawingPadding()) {
        val art = maxHeight * 0.24f
        val low = maxHeight < LowPhone
        Column(Modifier.fillMaxSize().padding(horizontal = Space.page)) {
            BoxWithConstraints(Modifier.weight(1f).fillMaxWidth()) {
                val room = maxHeight
                Column(
                    Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).heightIn(min = room),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    // The picture gets what the words leave, so both steps show on a small phone.
                    BoxWithConstraints(Modifier.weight(1f, fill = false).padding(top = Space.xs)) {
                        if (maxHeight >= LeastScene) DoorScene(Modifier.height(minOf(maxHeight, art)))
                    }
                    Wordmark(size = 34.sp, mark = false)
                    TopLine(Modifier.padding(top = 6.dp, bottom = if (low) Space.m else Space.l))
                    Column(Modifier.widthIn(max = 520.dp)) {
                        InstallStep { windows ->
                            Step(1, stringResource(if (windows) R.string.run_in_powershell else R.string.run_on_computer))
                        }
                        Spacer(Modifier.height(Space.s))
                        Step(2, stringResource(R.string.scan_shown_code))
                        Text(
                            stringResource(R.string.or_type_it),
                            Modifier.padding(start = 30.dp), style = Type.secondary, color = p.inkSecond,
                        )
                        Spacer(Modifier.height(Space.m))
                    }
                }
            }
            Column(
                Modifier.fillMaxWidth().padding(bottom = Space.xs),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                KalaButton(
                    stringResource(R.string.scan_code),
                    { model.go(Go.Pair(scan = true)) },
                    Modifier.widthIn(max = 520.dp).fillMaxWidth(),
                    icon = Icons.Rounded.QrCodeScanner,
                )
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(Space.l, Alignment.CenterHorizontally),
                    maxItemsInEachRow = if (low) 2 else 1,
                ) {
                    TextAction(stringResource(R.string.type_the_code), { model.go(Go.Pair(scan = false)) })
                    // The code comes first; an account is for those who want one.
                    TextAction(
                        model.account.email?.let { stringResource(R.string.signed_in_named, it) }
                            ?: stringResource(R.string.sign_in),
                        { model.go(Go.Account) },
                        Modifier.testTag("open-account"),
                        color = p.inkSecond,
                    )
                }
            }
        }
    }
}

/** What it is for, and why to trust it. The second line breaks between its halves alone, if it can. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TopLine(modifier: Modifier) {
    Column(modifier, Arrangement.spacedBy(Space.xxs), Alignment.CenterHorizontally) {
        Text(
            stringResource(R.string.top_line),
            style = Type.bodyStrong.copy(lineBreak = LineBreak.Heading), color = kala.ink, textAlign = TextAlign.Center,
        )
        FlowRow(
            Modifier.semantics(mergeDescendants = true) {},
            horizontalArrangement = Arrangement.spacedBy(Space.xxs, Alignment.CenterHorizontally),
        ) {
            listOf(R.string.proof_it_is, R.string.proof_it_needs).forEach { half ->
                Text(
                    stringResource(half),
                    style = Type.footnote.copy(lineBreak = LineBreak.Heading), color = kala.inkSecond, textAlign = TextAlign.Center,
                )
            }
        }
    }
}

@Composable
private fun Step(number: Int, text: String) {
    Row(Modifier.padding(bottom = Space.xxs).semantics(mergeDescendants = true) { heading() }) {
        Text("$number", Modifier.width(30.dp), style = Type.title, color = kala.sageText)
        Text(text, Modifier.padding(top = 3.dp), style = Type.bodyStrong.copy(lineBreak = LineBreak.Heading))
    }
}

/**
 * The line that installs KalaReach, for either kind of computer, with copy and share, under
 * [heading], which is told whether the line for Windows is shown; [inset] is how far in it stands.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun InstallStep(inset: Dp = 30.dp, heading: @Composable (windows: Boolean) -> Unit) {
    val p = kala
    var windows by rememberSaveable { mutableIntStateOf(0) }
    // Some Linux computers come without curl.
    var wget by rememberSaveable { mutableStateOf(false) }
    val command = when {
        windows == 1 -> Brand.INSTALL_WINDOWS
        wget -> Brand.INSTALL_WGET
        else -> Brand.INSTALL_UNIX
    }
    val context = LocalContext.current
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    var copied by remember { mutableStateOf(false) }

    // The Windows line runs in PowerShell alone: the older command window can't read it.
    heading(windows == 1)
    Column(Modifier.padding(start = inset)) {
        FlowRow(horizontalArrangement = Arrangement.spacedBy(Space.m)) {
            listOf(R.string.mac_or_linux, R.string.windows).forEachIndexed { i, name ->
                val on = windows == i
                Box(
                    Modifier.selectable(on, role = Role.Tab) { windows = i; copied = false }.heightIn(min = TouchTarget),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        stringResource(name),
                        Modifier.drawBehind {
                            if (on) drawLine(p.sageText, Offset(0f, size.height + 4.dp.toPx()), Offset(size.width, size.height + 4.dp.toPx()), 2.dp.toPx())
                        },
                        style = Type.footnoteStrong,
                        color = if (on) p.ink else p.inkThird,
                    )
                }
            }
        }
        CodeBlock(Modifier.fillMaxWidth(), scroll = false) {
            // Never broken before "| sh": the address starts its own line.
            val cut = command.indexOf("https://")
            // All of the line has to be there, so with large text it shrinks further than the text does.
            val least = with(LocalDensity.current) { 9.dp.toSp() }
            // No lower for Windows, whose longer line is smaller: nothing moves under the finger that chooses.
            Column(Modifier.heightIn(min = 36.dp), verticalArrangement = Arrangement.Center) {
                listOf(command.substring(0, cut).trim(), command.substring(cut)).forEach { line ->
                    BasicText(
                        line,
                        style = Type.mono.copy(color = p.blockText),
                        maxLines = 1,
                        softWrap = false,
                        autoSize = TextAutoSize.StepBased(minFontSize = least, maxFontSize = 14.sp),
                    )
                }
            }
        }
        Spacer(Modifier.height(Space.s))
        // Moved left by the button's padding, so that the share sign lines up with the block.
        FlowRow(Modifier.offset(x = -Space.xs), horizontalArrangement = Arrangement.spacedBy(Space.s)) {
            TextAction(stringResource(R.string.send_to_computer), { share(context, command) }, icon = Icons.Rounded.Share)
            TextAction(
                stringResource(if (copied) R.string.copied else R.string.copy),
                {
                    scope.launch {
                        clipboard.setClipEntry(ClipEntry(ClipData.newPlainText("install", command)))
                        copied = true
                        delay(2000)
                        copied = false
                    }
                },
                icon = Icons.Rounded.ContentCopy,
            )
        }
        // As high for Windows, for the same reason.
        FlowRow(
            Modifier.heightIn(min = TouchTarget),
            horizontalArrangement = Arrangement.spacedBy(Space.xxs),
            verticalArrangement = Arrangement.Center,
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            Text(stringResource(R.string.one_line), style = Type.caption, color = p.inkThird)
            if (windows == 0) {
                TextAction(
                    stringResource(if (wget) R.string.use_curl else R.string.no_curl),
                    { wget = !wget; copied = false },
                    style = Type.caption,
                )
            }
        }
    }
}

private fun share(context: Context, text: String) {
    val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
    context.startActivity(Intent.createChooser(send, null))
}
