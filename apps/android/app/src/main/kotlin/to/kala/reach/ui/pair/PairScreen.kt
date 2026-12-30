// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Pairing: the camera at once, or eight characters; progress in place, then straight to the machine.

package to.kala.reach.ui.pair

import android.Manifest
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.brand.Brand
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.KalaTheme
import to.kala.reach.design.Signal
import to.kala.reach.design.SignalMark
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.PairRelay
import to.kala.reach.ui.first.InstallStep
import uniffi.kr_core.PairStep
import uniffi.kr_core.Trouble

private const val LENGTH = 8

/** What may be typed, with the look-alikes that the code leaves out taken for the ones it has. */
private fun clean(text: String): String {
    val t = text.trim().let { if (it.startsWith(Brand.PAIR_SCHEME + ":", ignoreCase = true)) it.substringAfter(':').trimStart('/') else it }
    return buildString {
        for (c in t) {
            val d = when (c) {
                '0', 'O' -> 'o'
                'I' -> 'i'
                'l' -> 'L'
                else -> c
            }
            if (d.isLetterOrDigit() && d.code < 128) append(d)
            if (length == LENGTH) break
        }
    }
}

/**
 * What stands in the places once [now] is in the field, where [code] was. One character more than fits
 * begins a new code, as the first one after a failure does, and so does a whole code put in behind it.
 */
internal fun typedInto(code: String, now: String): String {
    val added = if (now.startsWith(code)) clean(now.substring(code.length)) else ""
    return if (added.length == LENGTH || code.length == LENGTH && added.isNotEmpty()) added else clean(now)
}

/**
 * What is still to be asked for: the camera, and on Android 17 and later the local network, without
 * which a computer at home is only reached through a relay.
 */
private fun missing(context: Context, camera: Boolean): Array<String> = buildList {
    if (camera) add(Manifest.permission.CAMERA)
    if (Build.VERSION.SDK_INT >= 37) add(Manifest.permission.ACCESS_LOCAL_NETWORK)
}.filter { ContextCompat.checkSelfPermission(context, it) != PackageManager.PERMISSION_GRANTED }.toTypedArray()

/** How far a pairing has got, or why it stopped. */
private data class Progress(val step: PairStep? = null, val problem: String? = null, val busy: Boolean = false)

@Composable
fun PairScreen(model: AppModel, scan: Boolean, link: String?) {
    var camera by rememberSaveable { mutableStateOf(scan) }
    var code by rememberSaveable { mutableStateOf("") }
    var progress by remember { mutableStateOf(Progress()) }
    var confirm by rememberSaveable(link) { mutableStateOf(link) }
    // Another computer, which may have nothing on it yet. The first one's steps stood before this.
    val another = rememberSaveable { model.machines.isNotEmpty() }
    val scope = rememberCoroutineScope()
    var job by remember { mutableStateOf<Job?>(null) }
    val context = LocalContext.current

    fun pair(text: String) {
        if (job?.isActive == true) return
        progress = Progress(PairStep.Looking, busy = true)
        job = scope.launch {
            try {
                // A step can reach the screen after the failure that ended the try, and would hide it.
                model.newest = model.core.pair(text, PairRelay {
                    if (progress.problem == null) progress = Progress(it, busy = true)
                })
                model.welcome = true
                delay(700)
                // To Machines, where the new one comes first, with the question about notifications over it.
                if (!model.prefs.askedNotifications) model.offerNotifications = true
                model.homeTab = 0
                model.go(Go.Home)
            } catch (e: Trouble) {
                progress = Progress(problem = model.words(e))
            }
        }
    }

    // As on the iPhone: the error goes with what was typed, and the camera reads the code again.
    fun again() {
        progress = Progress()
        code = ""
    }

    // The camera side is dark, so the system's own icons have to be light over it.
    val window = LocalActivity.current?.window
    val view = LocalView.current
    if (camera && window != null) {
        DisposableEffect(window) {
            val bars = WindowCompat.getInsetsController(window, view)
            val status = bars.isAppearanceLightStatusBars
            val navigation = bars.isAppearanceLightNavigationBars
            bars.isAppearanceLightStatusBars = false
            bars.isAppearanceLightNavigationBars = false
            onDispose {
                bars.isAppearanceLightStatusBars = status
                bars.isAppearanceLightNavigationBars = navigation
            }
        }
    }

    Box(Modifier.fillMaxSize().background(if (camera) Color(0xFF050B0E) else kala.ground)) {
        Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding().padding(horizontal = Space.page)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                IconAction(
                    Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.back), { model.go(Go.Back) },
                    tint = if (camera) Color.White else kala.ink,
                )
            }
            if (camera) {
                CameraSide(
                    another = another,
                    progress = progress,
                    onCode = { text ->
                        // While it says why it stopped, the picture that stays in front isn't tried again.
                        // Nor after "Type the code instead": the camera sees one more before it is gone,
                        // and why that one failed would stand under the empty places.
                        if (camera && progress.problem == null && clean(text).length == LENGTH && job?.isActive != true) pair(text)
                    },
                    typeInstead = {
                        camera = false
                        // What went wrong with a scanned code says nothing about one that is typed.
                        if (job?.isActive != true) progress = Progress()
                    },
                    again = ::again,
                )
            } else {
                TypeSide(
                    code = code,
                    progress = progress,
                    onCode = { next ->
                        if (next != code && job?.isActive != true) {
                            code = next
                            progress = Progress()
                            if (next.length == LENGTH) pair(next)
                        }
                    },
                    // A whole code that came back after the system ended the app is sent from the keyboard.
                    onDone = { if (code.length == LENGTH) pair(code) },
                    scanInstead = {
                        camera = true
                        if (job?.isActive != true) progress = Progress()
                    },
                    again = ::again,
                )
            }
        }
    }

    confirm?.let { text ->
        AlertDialog(
            onDismissRequest = { confirm = null },
            title = { Text(stringResource(R.string.pair_link_title)) },
            text = { Text(stringResource(R.string.pair_link_body)) },
            confirmButton = {
                TextAction(stringResource(R.string.pair), {
                    confirm = null
                    camera = false
                    code = clean(text)
                    pair(text)
                })
            },
            dismissButton = { TextAction(stringResource(R.string.cancel), { confirm = null; model.go(Go.Back) }) },
        )
    }
}

@Composable
private fun CameraSide(another: Boolean, progress: Progress, onCode: (String) -> Unit, typeInstead: () -> Unit, again: () -> Unit) {
    val context = LocalContext.current
    var allowed by remember {
        mutableStateOf(ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED)
    }
    // It may have been switched on in the system's settings meanwhile.
    LifecycleResumeEffect(Unit) {
        allowed = ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
        onPauseOrDispose {}
    }
    var broken by remember { mutableStateOf(false) }
    var asked by rememberSaveable { mutableStateOf(false) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { answers ->
        answers[Manifest.permission.CAMERA]?.let { allowed = it }
        asked = true
    }
    LaunchedEffect(Unit) {
        val wanted = missing(context, camera = !asked)
        if (wanted.isNotEmpty()) ask.launch(wanted)
    }

    Column(Modifier.fillMaxSize(), horizontalAlignment = Alignment.CenterHorizontally) {
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                stringResource(R.string.point_at_code),
                Modifier.padding(top = Space.xs).semantics { heading() },
                style = Type.title, color = Color.White, textAlign = TextAlign.Center,
            )
            Text(
                stringResource(R.string.computer_shows_code),
                Modifier.padding(top = Space.xs, bottom = Space.l),
                style = Type.secondary, color = Color(0xFFB4BEC1), textAlign = TextAlign.Center,
            )
            Box(Modifier.widthIn(max = 420.dp).fillMaxWidth().aspectRatio(1f), contentAlignment = Alignment.Center) {
                if (broken) {
                    Text(
                        stringResource(R.string.camera_broken),
                        style = Type.secondary, color = Color.White, textAlign = TextAlign.Center,
                    )
                } else if (allowed) {
                    Scanner(Modifier.fillMaxSize().clip(RoundedCornerShape(24.dp)), onCode) { broken = true }
                } else {
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Text(
                            stringResource(R.string.camera_needed),
                            style = Type.secondary, color = Color.White, textAlign = TextAlign.Center,
                        )
                        TextAction(stringResource(R.string.open_settings), {
                            context.startActivity(
                                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null)))
                        }, color = Color(0xFF9DC4B7))
                    }
                }
                Corners(Modifier.fillMaxSize())
            }
            // The camera's side is dark in either theme.
            KalaTheme(dark = true) {
                Status(progress, again)
                if (another) Column(Modifier.widthIn(max = 420.dp).fillMaxWidth().padding(top = Space.l, bottom = Space.s)) {
                    InstallStep(inset = 0.dp) { windows ->
                        Text(
                            stringResource(if (windows) R.string.new_computer_windows else R.string.new_computer),
                            Modifier.padding(bottom = Space.xxs).semantics { heading() },
                            style = Type.bodyStrong, color = kala.ink,
                        )
                    }
                }
            }
        }
        KalaButton(
            stringResource(R.string.type_instead), typeInstead,
            Modifier.fillMaxWidth().padding(bottom = Space.s), kind = ButtonKind.Quiet,
        )
    }
}

/** Four corners of light around the camera. */
@Composable
private fun Corners(modifier: Modifier) {
    Canvas(modifier) {
        val inset = 2.dp.toPx()
        val arm = 34.dp.toPx()
        val w = 4.dp.toPx()
        val right = size.width - inset
        val bottom = size.height - inset
        fun line(a: Offset, b: Offset) = drawLine(Color.White, a, b, w, StrokeCap.Round)
        for ((x, dx) in listOf(inset to arm, right to -arm)) {
            for ((y, dy) in listOf(inset to arm, bottom to -arm)) {
                line(Offset(x, y), Offset(x + dx, y))
                line(Offset(x, y), Offset(x, y + dy))
            }
        }
    }
}

@Composable
private fun TypeSide(
    code: String,
    progress: Progress,
    onCode: (String) -> Unit,
    onDone: () -> Unit,
    scanInstead: () -> Unit,
    again: () -> Unit,
) {
    val p = kala
    val focus = remember { FocusRequester() }
    val context = LocalContext.current
    val network = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        if (!progress.busy) focus.requestFocus()
    }
    // Also after a failure, for a code that came by a link: what is wrong with it is put right here.
    LaunchedEffect(progress.busy) { if (!progress.busy) focus.requestFocus() }
    LaunchedEffect(Unit) {
        missing(context, camera = false).takeIf { it.isNotEmpty() }?.let(network::launch)
    }
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
        Text(stringResource(R.string.type_the_code), Modifier.padding(top = Space.s).semantics { heading() }, style = Type.pageTitle)
        Text(
            stringResource(R.string.eight_characters),
            Modifier.padding(top = Space.xs, bottom = Space.xl), style = Type.body, color = p.inkSecond,
        )
        val say = stringResource(R.string.code_field, code.length)
        BasicTextField(
            // The places show no cursor but the next free one, so it is always behind the last character.
            value = TextFieldValue(code, TextRange(code.length)),
            onValueChange = { onCode(typedInto(code, it.text)) },
            modifier = Modifier
                .fillMaxWidth()
                .focusRequester(focus)
                .testTag("code")
                .semantics { contentDescription = say },
            // Never switched off, or it would lose the keyboard; while it pairs, what is typed counts for nothing.
            singleLine = true,
            // A password field gives a number row and no suggestions on most keyboards.
            keyboardOptions = KeyboardOptions(
                capitalization = KeyboardCapitalization.None,
                autoCorrectEnabled = false,
                keyboardType = KeyboardType.Password,
                imeAction = ImeAction.Done,
            ),
            keyboardActions = KeyboardActions(onDone = { onDone() }),
            decorationBox = { _ -> Cells(code) },
        )
        Text(
            stringResource(R.string.connects_by_itself),
            Modifier.fillMaxWidth().padding(top = Space.s), style = Type.footnote, color = p.inkThird,
            textAlign = TextAlign.Center,
        )
        Status(progress) {
            again()
            focus.requestFocus()
        }
        Row(Modifier.fillMaxWidth().padding(top = Space.s), horizontalArrangement = Arrangement.Center) {
            TextAction(stringResource(R.string.paste), {
                val clip = context.getSystemService(ClipboardManager::class.java).primaryClip
                clip?.getItemAt(0)?.text?.let { onCode(clean(it.toString())) }
            }, icon = Icons.Rounded.ContentPaste)
            Spacer(Modifier.width(Space.l))
            TextAction(stringResource(R.string.scan_instead), scanInstead)
        }
    }
}

/** Eight places, four and four. */
@Composable
private fun Cells(code: String) {
    val p = kala
    Row(Modifier.fillMaxWidth().height(64.dp), verticalAlignment = Alignment.CenterVertically) {
        for (i in 0 until LENGTH) {
            if (i == LENGTH / 2) Text("–", Modifier.padding(horizontal = 4.dp), color = p.inkThird, style = Type.title)
            Column(Modifier.weight(1f).padding(horizontal = 3.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                Text(code.getOrNull(i)?.toString().orEmpty(), style = Type.mono.copy(fontSize = 26.sp, lineHeight = 32.sp), maxLines = 1)
                Spacer(Modifier.height(4.dp))
                Box(
                    Modifier.fillMaxWidth().height(2.dp).background(
                        when {
                            i < code.length -> p.ink
                            i == code.length -> p.sageText
                            else -> p.line
                        }),
                )
            }
        }
    }
}

/** One line of progress, in place, or why it stopped. */
@Composable
private fun Status(progress: Progress, again: () -> Unit) {
    val p = kala
    val words = progress.problem ?: when (val step = progress.step) {
        PairStep.Looking -> stringResource(R.string.looking)
        PairStep.Connecting -> stringResource(R.string.connecting)
        PairStep.Checking -> stringResource(R.string.checking)
        is PairStep.Done -> stringResource(R.string.paired_with, step.name)
        null -> return
    }
    val ink = if (progress.problem != null) p.danger else p.ink
    Row(
        Modifier.fillMaxWidth().padding(top = Space.m).semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (progress.problem == null) {
            SignalMark(if (progress.step is PairStep.Done) Signal.Finished else Signal.Working, null, Modifier.padding(end = Space.xs))
        }
        Text(words, style = Type.secondaryStrong, color = ink, textAlign = TextAlign.Center)
    }
    if (progress.problem != null) Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
        TextAction(stringResource(R.string.try_again), again)
    }
}
