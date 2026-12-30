// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The session's terminal. The grid is as big as the machine says it is; a grid wider or taller
// than the screen is panned. The machine takes this phone's size only when the phone types.

package to.kala.reach.ui.terminal

import android.content.ClipboardManager
import android.graphics.Paint
import android.graphics.Typeface
import android.os.Looper
import android.view.WindowInsets
import android.view.inputmethod.InputMethodManager
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.withFrameNanos
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.map
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isCtrlPressed
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import org.connectbot.terminal.ComposeController
import org.connectbot.terminal.SelectionController
import org.connectbot.terminal.Terminal
import org.connectbot.terminal.TerminalAccessibilityOptions
import org.connectbot.terminal.TerminalEmulator
import org.connectbot.terminal.TerminalEmulatorFactory
import to.kala.reach.R
import to.kala.reach.design.Dark
import to.kala.reach.design.Light
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.SessionRef
import to.kala.reach.model.isAgent
import to.kala.reach.model.onMain
import to.kala.reach.ui.ProblemLine
import to.kala.reach.ui.session.ANSI_DARK
import to.kala.reach.ui.session.ANSI_LIGHT
import to.kala.reach.ui.session.Commands
import uniffi.kr_core.MachineLink
import uniffi.kr_core.RemoteTerminal
import uniffi.kr_core.TerminalScreen
import uniffi.kr_core.asksSecret
import uniffi.kr_core.safePaste
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.TermSize
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.roundToInt

private const val SMALLEST = 8f
private const val LARGEST = 24f

/** The terminal of one session: what the core draws into and what is typed back. */
@Stable
private class Remote(val model: AppModel, val mods: Modifiers) : TerminalScreen {
    var size by mutableStateOf<TermSize?>(null)
    var drawn by mutableStateOf(false)
    /** The connection that is up now has drawn. Until then what shows may be long out of date. */
    var live by mutableStateOf(false)
    var gone by mutableStateOf(false)
    var link: RemoteTerminal? = null
    lateinit var emulator: TerminalEmulator
    private val filter = Osc8Filter()
    private val repeats = Repeats()

    // The core calls these on one thread. What a fresh screen brings is held until its bytes are
    // here and goes in at once: the view cuts its rows when it gets narrower, and may lose some
    // when it gets shorter.
    private var shows = false
    private var reset = false
    private var cols = 0
    private var rows = 0
    private var next: TermSize? = null

    override fun clear() {
        filter.reset()
        repeats.reset()
        reset = true
    }

    override fun draw(bytes: ByteArray) {
        var shown = repeats.filter(filter.filter(bytes))
        // A full reset (RIS): screen, scrollback and modes.
        if (reset) shown = "\u001bc\u001b[3J".toByteArray() + shown
        reset = false
        next?.let(::resize)
        next = null
        if (shown.isNotEmpty()) emulator.writeInput(shown)
        shows = true
        if (!drawn) onMain { drawn = true }
        if (!live) onMain {
            live = true
            stopBefore()
        }
    }

    override fun size(size: TermSize) {
        // More rows are taken as they come. A new width or fewer rows, once something shows, are
        // followed by a fresh screen, and the two go in together.
        if (shows && (size.cols.toInt() != cols || size.rows.toInt() < rows)) {
            next = size
        } else {
            next = null
            resize(size)
        }
    }

    private fun resize(size: TermSize) {
        cols = size.cols.toInt()
        rows = size.rows.toInt()
        emulator.resize(size.rows.toInt(), size.cols.toInt())
        onMain { this.size = size }
    }

    /** The computer is being reached again. */
    var away by mutableStateOf(false)

    /**
     * Without the computer the picture is old, so the keys of the row rest until it is back. What
     * is typed meanwhile still goes to the core, which sends all of it or none: a line with a part
     * left out would be another command.
     */
    override fun link(link: MachineLink) = onMain { away = link != MachineLink.Connected }

    val keys get() = live && !away

    override fun problem(text: String) = onMain { model.problem = text }

    override fun ended() = onMain { gone = true }

    /** The same terminal in the look before, which goes on until this one has drawn. */
    var before: RemoteTerminal? = null

    /** Nothing is typed into a screen that was not seen. In another look, the one before was. */
    fun type(bytes: ByteArray) {
        (if (live) link else before)?.typeIn(bytes)
    }

    fun stopBefore() {
        before?.stop()
        before = null
    }

    private val pastes = Pastes()

    /** Into the program as a paste: between the marks, where it asks for them. */
    fun paste(text: String) {
        // Without its control characters, pasted text can't end the paste early and type commands of its own.
        val clean = safePaste(text)
        if (runsLines(clean)) pastes.expect(clean)
        emulator.pasteText(clean)
    }

    /** What the terminal view hands over to be sent. */
    fun send(data: ByteArray) {
        val bytes = legacy(data)
        val text = bytes.decodeToString()
        if (pastes.handsBack(bytes)) return type(bytes)
        // A keyboard's clipboard key puts its text in as one piece. Typed, each line of it would run.
        if (runsLines(text)) {
            mods.off()
            return paste(text)
        }
        val clean = typed(bytes)
        // Held Ctrl and Alt are for a key, not for what is left of a longer piece.
        type(if (clean === bytes) mods.apply(bytes) else clean)
    }
}

/** One terminal's page, over a change of its look. */
private class Page {
    var open = false
    var last: RemoteTerminal? = null
}

/** Width and height of one cell, measured as the terminal view measures them. */
private fun cell(typeface: Typeface, px: Float): Pair<Float, Float> {
    val paint = Paint().apply {
        this.typeface = typeface
        textSize = px
    }
    val metrics = paint.fontMetrics
    return paint.measureText("M") to ceil(metrics.descent - metrics.ascent)
}

@Composable
fun TerminalPane(model: AppModel, ref: SessionRef, session: Session, commands: Commands, modifier: Modifier) {
    val p = kala
    val context = LocalContext.current
    val density = LocalDensity.current
    val typeface = remember { terminalTypeface(context) }
    val mods = remember(ref) { Modifiers() }
    var textSize by remember { mutableFloatStateOf(model.prefs.terminalTextSize.toFloat()) }
    var keyboard by rememberSaveable { mutableStateOf(false) }
    val focus = remember { FocusRequester() }

    // The look that the program believes in and chose its colours for. Where nobody knows it, the phone's.
    val look = if (session.dark ?: p.dark) Dark else Light
    // A line that scrolls away keeps the colours it was drawn with, so the colours are set before
    // anything is drawn, and another look draws it all again.
    val remote = remember(ref, look) {
        Remote(model, mods).also { remote ->
            remote.emulator = TerminalEmulatorFactory.create(
                looper = Looper.getMainLooper(),
                initialRows = 24,
                initialCols = 80,
                defaultForeground = look.ttyText,
                defaultBackground = look.tty,
                onKeyboardInput = remote::send,
                // What a program prints never writes the clipboard, so there is no onClipboardCopy.
                autoDetectUrls = true,
                maxScrollbackLines = 5000,
            )
            remote.emulator.setAnsiPalette((if (look.dark) ANSI_DARK else ANSI_LIGHT).map { it.toArgb() }.toIntArray())
            remote.emulator.setDefaultColors(look.ttyText.toArgb(), look.tty.toArgb())
        }
    }
    val emulator = remote.emulator

    BoxWithConstraints(modifier.fillMaxSize()) {
        val (cellWidth, cellHeight) = cell(typeface, with(density) { textSize.sp.toPx() })
        // What would fit, leaving the key row its place.
        val pad = with(density) { 8.dp.toPx() }
        val keys = with(density) { 56.dp.toPx() }
        val cols = floor((constraints.maxWidth - pad) / cellWidth).toInt().coerceIn(20, 500)
        val rows = floor((constraints.maxHeight - keys) / cellHeight).toInt().coerceIn(5, 300)
        val fits = TermSize(cols.toUShort(), rows.toUShort())

        val view = LocalView.current
        var composer by remember(emulator) { mutableStateOf<ComposeController?>(null) }
        // The terminal has the focus: what an attached keyboard types is for it. A word that is still
        // being built stays with the on-screen keyboard, which holds its own copy of it.
        var typing by remember { mutableStateOf(false) }
        val window = remember(view) { generateSequence(view.parent) { it.parent }.filterIsInstance<KeysFirst>().firstOrNull() }
        DisposableEffect(window, emulator) {
            window?.first = { typing && composer?.getComposedText().isNullOrEmpty() && chord(it) }
            onDispose { window?.first = null }
        }
        val keyboards = remember(context) { context.getSystemService(InputMethodManager::class.java) }
        // A word still being built is all that the keyboard holds back. What a key of the row does,
        // and a paste, come after it.
        fun afterWord(action: () -> Unit) {
            val composing = composer
            if (composing == null || composing.getComposedText().isEmpty()) return action()
            composing.stopComposeMode()
            composing.startComposeMode()
            // The keyboard holds the word too, and would send it a second time.
            keyboards.restartInput(window?.findFocus())
            // The library hands the word over on a queue of its own. Key 0 is no key: the call
            // returns once the word is through, so that what is posted here runs after it.
            emulator.dispatchKey(0, 0)
            view.post { action() }
        }
        val lifecycle = LocalLifecycleOwner.current
        // The program in front reads without showing what is typed, as a password is read.
        val hidden by rememberUpdatedState(session.password != null)
        LaunchedEffect(composer) {
            val composer = composer ?: return@LaunchedEffect
            lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                // The keyboard's language changes without a word to the app, so it is asked.
                val words = flow {
                    while (true) {
                        emit(buildsWords(keyboards))
                        delay(400)
                    }
                }
                // The computer can't say that a password is asked for on Windows or behind ssh, so
                // the line with the cursor is read too, before anything is typed there.
                val asked = Cursor.screens(emulator).map { Cursor.line(emulator) }.distinctUntilChanged()
                    .map(::asksSecret).distinctUntilChanged()
                // Ctrl or Alt held in the key row is for one letter, typed as it is. A password is
                // never composed: the word would stand on the screen, and the keyboard may keep it.
                combine(words, asked, snapshotFlow { (mods.bits != 0) to hidden }) { builds, asks, (held, unshown) ->
                    builds && !asks && !unshown && !(held && composer.getComposedText().isEmpty())
                }.collect { wanted -> if (wanted != composer.isComposeModeActive) composer.toggleComposeMode() }
            }
        }
        // Only while the screen is in front: a shown session gets no push, and an answer from a
        // notification brings the connection up while the app is away.
        val page = remember(ref) { Page() }
        LifecycleStartEffect(ref) {
            page.open = true
            onStopOrDispose {
                // The keyboard was for this terminal; it must not stay over the next screen. Asked
                // of the window: Compose's own controller does nothing while the terminal has focus.
                view.windowInsetsController?.hide(WindowInsets.Type.ime())
                page.open = false
                page.last?.stop()
                page.last = null
            }
        }
        LifecycleStartEffect(remote) {
            remote.live = false
            remote.away = false
            remote.before = page.last
            page.last = null
            remote.link = model.core.terminal(ref.machine, ref.session, fits, remote)
            onStopOrDispose {
                remote.stopBefore()
                // Only the look changes: what is typed goes on without a gap.
                if (page.open && remote.live) page.last = remote.link else remote.link?.stop()
                remote.link = null
            }
        }
        LaunchedEffect(fits) { remote.link?.fits(fits) }
        // The size may be changed in Settings, which stands beside this on a wide screen.
        val chosen = model.prefs.terminalTextSize
        LaunchedEffect(chosen) { if (textSize.roundToInt() != chosen) textSize = chosen.toFloat() }

        Column(Modifier.fillMaxSize()) {
            val size = remote.size
            val gridRows = size?.rows?.toInt() ?: rows
            val gridCols = size?.cols?.toInt() ?: cols
            // The view would size the grid from its own layout, which is a frame behind a change of
            // the grid or of the text size: for that frame it would narrow the grid, and what is cut
            // off is lost. So it leaves the grid alone until its layout has caught up.
            val shape = Triple(gridCols, gridRows, textSize)
            var laidOut by remember { mutableStateOf<Triple<Int, Int, Float>?>(null) }
            LaunchedEffect(shape) {
                repeat(2) { withFrameNanos {} }
                laidOut = shape
            }
            val across = rememberScrollState()
            val down = rememberScrollState()
            val wide = gridCols > cols
            val tall = gridRows > rows
            // A full-screen program on the machine draws its own history, so a drag there is for it.
            val theirs = session.kind != SessionKind.SHELL
            // A grid taller than the room shows the line being typed on. The keyboard takes half
            // the room before the machine takes the new size, and the end of the grid may be empty.
            // It follows when the line changes, so a drag to read higher up stays while it doesn't.
            // Keyed on how far it can scroll: the room shrinks a little at a time as the keyboard rises.
            var selection by remember { mutableStateOf<SelectionController?>(null) }
            LaunchedEffect(emulator, cellHeight, down.maxValue, gridRows, remote.drawn) {
                var followed: Int? = null
                Cursor.screens(emulator).map { Cursor.row(emulator) }.distinctUntilChanged().collectLatest { row ->
                    // A program that draws its screen again leaves the cursor part way for a
                    // moment, so a new line counts once it has stayed.
                    if (followed != null) delay(50)
                    // A frame for the drawing to settle.
                    withFrameNanos {}
                    // Selected text stays where the person marked it.
                    if (row == followed || selection?.isSelectionActive == true) return@collectLatest
                    followed = row
                    // Two lines of room under the cursor, but never the cursor above the room.
                    val under = minOf((row + 3) * cellHeight - down.viewportSize, row * cellHeight)
                    down.scrollTo(under.roundToInt().coerceIn(0, down.maxValue))
                }
            }
            val description = stringResource(R.string.terminal)
            // The waiting words sit over the scrolled grid, not inside it.
            Box(Modifier.weight(1f).fillMaxWidth().background(look.tty), contentAlignment = Alignment.Center) {
                Box(
                    Modifier
                        .fillMaxSize()
                        .clipToBounds()
                        .pointerInput(theirs, wide, tall, cellHeight, session.front, remote.keys) {
                            dragAndPinch(
                                pan = if (wide) across else null,
                                lift = if (tall) down else null,
                                // An agent scrolls its text. Any other program gets arrows, which
                                // move its cursor, so a drag that shows more of the grid isn't for it.
                                onward = session.isAgent,
                                // What only prints lines leaves its history here, so a drag is the
                                // view's unless the program draws the whole screen.
                                program = {
                                    if (theirs && remote.keys && Cursor.fullScreen(emulator)) {
                                        { lines -> model.core.scroll(ref.machine, ref.session, session.front, lines) }
                                    } else null
                                },
                                selecting = { selection?.isSelectionActive == true },
                                line = cellHeight,
                                zoom = {
                                    textSize = (textSize * it).coerceIn(SMALLEST, LARGEST)
                                    model.prefs.terminalTextSize = textSize.roundToInt()
                                },
                            )
                        }
                        .padding(horizontal = 4.dp)
                        .horizontalScroll(across, enabled = false)
                        .verticalScroll(down, enabled = false)
                        .testTag("terminal")
                        .onFocusChanged { typing = it.hasFocus }
                        .semantics { contentDescription = description },
                ) {
                    Terminal(
                        terminalEmulator = emulator,
                        resizeSuspended = !remote.drawn || laidOut != shape,
                        // Exactly the grid: the view takes its rows and columns from its size. (Forcing
                        // them instead draws a frame around the grid.)
                        modifier = Modifier
                            .wrapContentSize(Alignment.TopStart, unbounded = true)
                            .size(
                                width = with(density) { (ceil(cellWidth * gridCols) + 1).toDp() },
                                height = with(density) { (cellHeight * gridRows + 1).toDp() }),
                        typeface = typeface,
                        initialFontSize = textSize.sp,
                        minFontSize = textSize.sp,
                        maxFontSize = textSize.sp,
                        backgroundColor = look.tty,
                        foregroundColor = look.ttyText,
                        keyboardEnabled = true,
                        // A screen reader is told of each new line. An agent and a full-screen
                        // program redraw without end, which would never stop being read out: their
                        // lines are there to be explored, and an agent's words are in the conversation.
                        accessibilityOptions = TerminalAccessibilityOptions(
                            announceOutput = session.kind != SessionKind.AGENT && session.kind != SessionKind.SCREEN),
                        onSelectionControllerAvailable = { selection = it },
                        onComposeControllerAvailable = { composer = it },
                        showSoftKeyboard = keyboard,
                        focusRequester = focus,
                        onTerminalTap = { keyboard = true },
                        onImeVisibilityChanged = { keyboard = it },
                        onHyperlinkClick = { url -> to.kala.reach.ui.session.openLink(model, ref, url) },
                        onPasteRequest = {
                            afterWord {
                                // Held Ctrl or Alt is for the next key, not for a pasted letter.
                                mods.off()
                                paste(context, remote)
                            }
                        },
                        // These would otherwise go out as escape codes that not every program asked for.
                        onInterceptKey = { event ->
                            if (event.type != KeyEventType.KeyDown) {
                                false
                            } else when {
                                // As in a terminal on a desktop; Ctrl+V alone is for the program.
                                event.isCtrlPressed && event.isShiftPressed && event.key == Key.V -> {
                                    afterWord {
                                        mods.off()
                                        paste(context, remote)
                                    }
                                    true
                                }
                                event.isShiftPressed && event.key == Key.Enter -> {
                                    afterWord { remote.type((if (session.isAgent) "\u001b\r" else "\r").toByteArray()) }
                                    true
                                }
                                else -> false
                            }
                        },
                    )
                }
                if (!remote.live) {
                    // Over the picture from before, when there is one.
                    Text(
                        stringResource(R.string.connecting_terminal),
                        if (remote.drawn) Modifier.background(look.tty).padding(Space.s) else Modifier,
                        style = Type.secondary, color = look.inkThird, textAlign = TextAlign.Center,
                    )
                }
            }
            ProblemLine(model)
            // Dim while the keys type nothing.
            Box(Modifier.alpha(if (remote.keys) 1f else 0.4f)) {
                KeyRow(
                    mods,
                    keyboard = keyboard,
                    live = remote.keys,
                    send = { bytes -> afterWord { remote.type(bytes) } },
                    key = { bits, code -> afterWord { emulator.dispatchKey(bits, code) } },
                    hold = { take -> afterWord(take) },
                    toggleKeyboard = {
                        afterWord {
                            keyboard = !keyboard
                            if (keyboard) focus.requestFocus()
                        }
                    },
                )
            }
        }
    }
}

private fun paste(context: android.content.Context, remote: Remote) {
    val clip = context.getSystemService(ClipboardManager::class.java).primaryClip
    clip?.getItemAt(0)?.coerceToText(context)?.let { remote.paste(it.toString()) }
}

/**
 * What the terminal view doesn't do: it claims a drag or a pinch before the view sees it. A drag
 * pans a grid larger than the screen; up and down in a full-screen program scrolls the program;
 * two fingers change the size of the text. A finger that was held still first, or that moves while
 * text is selected, is selecting, and that is the view's.
 */
private suspend fun androidx.compose.ui.input.pointer.PointerInputScope.dragAndPinch(
    pan: ScrollState?,
    lift: ScrollState?,
    onward: Boolean,
    program: () -> ((Int) -> Unit)?,
    selecting: () -> Boolean,
    line: Float,
    zoom: (Float) -> Unit,
) {
    awaitEachGesture {
        val first = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
        val scroll = program()
        val held = selecting()
        var x = 0f
        var y = 0f
        var axis = 0
        var rest = 0f
        var spread = 0f
        var fingers = 1
        while (true) {
            val event = awaitPointerEvent(PointerEventPass.Initial)
            val down = event.changes.filter { it.pressed }
            if (down.isEmpty()) break
            if (down.size >= 2) {
                // All of it: a view that saw two fingers would zoom too, and stays zoomed when the
                // new text size starts its gestures over.
                event.changes.forEach { it.consume() }
                val apart = (down[0].position - down[1].position).getDistance()
                val middle = (down[0].positionChange().y + down[1].positionChange().y) / 2
                if (fingers == 2 && spread > 0f) {
                    if (abs(apart - spread) > 2f) {
                        zoom(apart / spread)
                    } else if (scroll != null) {
                        // Two fingers together scroll.
                        rest += middle
                        while (abs(rest) >= line) {
                            scroll(if (rest > 0) -1 else 1)
                            rest -= if (rest > 0) line else -line
                        }
                    }
                }
                spread = apart
                fingers = 2
                continue
            }
            if (fingers == 2) continue
            val change = down.first()
            val delta = change.positionChange()
            x += delta.x
            y += delta.y
            if (axis == 0 && (abs(x) > viewConfiguration.touchSlop || abs(y) > viewConfiguration.touchSlop)) {
                axis = when {
                    held || change.uptimeMillis - first.uptimeMillis >= viewConfiguration.longPressTimeoutMillis -> 3
                    abs(x) > abs(y) -> 1
                    else -> 2
                }
            }
            if (axis == 1 && pan != null) {
                pan.dispatchRawDelta(-delta.x)
                change.consume()
            } else if (axis == 2 && scroll != null && (lift == null || onward)) {
                // A grid taller than the room first, and what is left of the way is the program's.
                rest += delta.y + (lift?.dispatchRawDelta(-delta.y) ?: 0f)
                while (abs(rest) >= line) {
                    // A finger going down shows what is above.
                    scroll(if (rest > 0) -1 else 1)
                    rest -= if (rest > 0) line else -line
                }
                change.consume()
            } else if (axis == 2 && lift != null) {
                // The view itself scrolls back once the grid is at its top.
                val used = -lift.dispatchRawDelta(-delta.y)
                if (used != 0f) change.consume()
            }
        }
    }
}
