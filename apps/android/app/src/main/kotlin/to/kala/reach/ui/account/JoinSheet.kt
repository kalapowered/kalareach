// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Adding a computer of the account and letting a new phone into it: the other screen shows a number,
// the person taps the same one here. Also the other way round, when this is the new phone, which
// takes nothing before Done.

package to.kala.reach.ui.account

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.KalaButton
import to.kala.reach.design.KalaSheet
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.JoinKind
import to.kala.reach.model.JoinRelay
import to.kala.reach.model.JoinRequest
import to.kala.reach.model.decline
import to.kala.reach.model.offerIfNew
import to.kala.reach.push.Notifications
import to.kala.reach.ui.asks.Still
import to.kala.reach.ui.asks.watched
import uniffi.kr_core.JoinStep
import uniffi.kr_core.Joining
import uniffi.kr_core.Trouble

/** How the closing screen of a new phone was answered. SigningOut: our server has yet to hear it. */
private enum class Answer { Done, NotMe, SigningOut }

@Composable
fun JoinSheet(model: AppModel, request: JoinRequest) {
    var step by remember(request) { mutableStateOf<JoinStep?>(null) }
    var joining by remember(request) { mutableStateOf<Joining?>(null) }
    // Which try this is, so that a late word of an earlier one is not shown.
    var attempt by remember(request) { mutableStateOf(0) }
    var tapped by remember(request) { mutableStateOf(false) }
    var answer by remember(request) { mutableStateOf<Answer?>(null) }
    var answering by remember(request) { mutableStateOf(false) }
    // "Not me" was tapped about a new phone, which is still on the account.
    var turnedAway by remember(request) { mutableStateOf(false) }
    var problem by remember(request) { mutableStateOf<String?>(null) }
    var asked by remember(request) { mutableStateOf(false) }
    var removing by remember(request) { mutableStateOf(false) }
    // Why "That wasn't me" is not finished.
    var unfinished by remember(request) { mutableStateOf("") }
    val newPhone = request.kind == JoinKind.Waiting || request.kind == JoinKind.LetIn
    // The other phone's name, while the closing screen waits for its answer.
    val letIn = if (newPhone) model.account.letIn else null

    fun close() {
        joining?.stop()
        model.join = null
        model.offerIfNew()
    }

    fun start() {
        joining?.stop()
        attempt += 1
        tapped = false
        step = JoinStep.Connecting
        val mine = attempt
        val relay = JoinRelay { now -> if (mine == attempt) step = now }
        joining = when (val kind = request.kind) {
            is JoinKind.Computer -> model.core.addComputer(kind.device.id.also { model.offeredNow += it }, relay)
            is JoinKind.NewPhone -> model.core.addPhone(kind.device.id.also { model.offeredNow += it }, relay)
            JoinKind.Waiting, JoinKind.LetIn -> model.core.waitToBeAdded(relay)
        }
    }

    fun reject() {
        answering = true
        model.scope.launch {
            answer = try {
                model.core.rejectLetIn()
                Answer.NotMe
            } catch (e: Trouble) {
                unfinished = model.words(e)
                Answer.SigningOut
            }
            answering = false
        }
    }

    fun remove(device: String) {
        if (removing) return
        removing = true
        problem = null
        model.scope.launch {
            try {
                model.core.removeDevice(device)
                // Not another sheet that came up meanwhile.
                if (model.join === request) close()
            } catch (e: Trouble) {
                problem = model.words(e)
            }
            removing = false
        }
    }

    // Once the person said yes, the sheet is theirs: nothing else moves it aside.
    fun accept() {
        model.join = request.copy(offered = false)
    }

    LaunchedEffect(request) {
        if (request.kind == JoinKind.LetIn && model.account.letIn == null) return@LaunchedEffect close()
        // A computer that rose by itself asks first; a new phone is asked about with its numbers up.
        if (request.asksFirst || request.kind == JoinKind.LetIn) return@LaunchedEffect
        // Its numbers are coming: from here an ask that arrives must not take the sheet away.
        if (request.offered) {
            model.join = request.copy(offered = false)
            return@LaunchedEffect
        }
        // Made again by the system, the screen has lost its comparison, and the computer gives one
        // for each `kr pair`. Starting another by itself would only fail.
        if (model.started === request) return@LaunchedEffect close()
        model.started = request
        start()
    }
    DisposableEffect(request) { onDispose { joining?.stop() } }
    // While numbers show, nothing comes up over them and nothing behind them can be read: a name
    // there, or in a notification, could have a number written into it.
    val comparing = step is JoinStep.Pick || step is JoinStep.Show || step is JoinStep.Confirming ||
        step is JoinStep.Digits
    val whole = comparing || request.kind is JoinKind.NewPhone
    DisposableEffect(comparing) {
        Notifications.quiet = comparing
        onDispose { Notifications.quiet = false }
    }
    LaunchedEffect(step) {
        if (step is JoinStep.Done && !newPhone) {
            delay(2_200)
            close()
        }
        // Let in, and then the other phone left before the account said so: nothing is coming.
        if (step is JoinStep.Done && newPhone) {
            delay(3_000)
            if (model.account.letIn == null && answer == null && !answering) close()
        }
    }
    // Gone without an answer here: this phone was signed out meanwhile, or the other one removed.
    LaunchedEffect(letIn) {
        if (letIn != null) asked = true else if (asked && answer == null && !answering) close()
    }
    LaunchedEffect(answer) {
        if (answer == Answer.Done) {
            delay(1_600)
            close()
        }
    }

    // It stays until it is answered, also the next time the app is opened.
    val state = rememberModalBottomSheetState(skipPartiallyExpanded = true) {
        it != SheetValue.Hidden || !newPhone || model.account.letIn == null
    }
    // Back asks to close even when the sheet may not.
    KalaSheet(onDismiss = { if (!newPhone || model.account.letIn == null) close() }, state = state, stays = true) {
        Column(
            Modifier.navigationBarsPadding().fillMaxWidth()
                .then(if (whole) Modifier.fillMaxHeight() else Modifier)
                // Large text or a phone on its side must not push "Not me" out of reach.
                .verticalScroll(rememberScrollState())
                .padding(horizontal = Space.page).padding(bottom = Space.l).testTag("join"),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(Space.m),
        ) {
            val kind = request.kind
            val answered = answer
            if (answered == Answer.Done) {
                Checked()
                Title(stringResource(R.string.this_phone_is_in))
            } else if (answered == Answer.NotMe) {
                Title(stringResource(R.string.everybody_out))
                Note(stringResource(R.string.everybody_out_note))
                Plain(stringResource(R.string.close), ::close)
            } else if (answered == Answer.SigningOut) {
                Title(stringResource(R.string.nothing_used))
                Note(unfinished)
                Plain(stringResource(R.string.close), ::close)
            } else if (answering) {
                Title(stringResource(R.string.signing_everybody_out))
                Spinner()
            } else if (letIn != null) {
                // Says what the person has just done on the other phone: its name could be a lie.
                Title(stringResource(R.string.you_let_in, letIn))
                val done = remember { Still() }
                KalaButton(
                    stringResource(R.string.done),
                    {
                        if (done.counts()) {
                            // The computers that came with it arrive by themselves: none asks now.
                            model.offeredNow += model.account.devices.filter { it.computer }.map { it.id }
                            model.core.confirmLetIn()
                            answer = Answer.Done
                        }
                    },
                    Modifier.fillMaxWidth().testTag("done").watched(done),
                )
                val notMe = remember { Still() }
                KalaButton(
                    stringResource(R.string.that_wasnt_me),
                    { if (notMe.counts()) reject() },
                    Modifier.fillMaxWidth().testTag("not-me").watched(notMe),
                    kind = ButtonKind.Plain,
                )
            } else if (kind is JoinKind.NewPhone) {
                val strange = stringResource(R.string.not_you_change_password)
                NewPhone(
                    kind.device.name, step, tapped,
                    pick = { tapped = true; joining?.pick(it) },
                    notMe = {
                        tapped = true
                        turnedAway = true
                        model.decline(kind.device.id)
                        joining?.notMe()
                    },
                    tryAgain = ::start,
                    turnAway = {
                        turnedAway = true
                        model.decline(kind.device.id)
                        step = JoinStep.Failed(strange, again = false)
                    },
                    remove = if (turnedAway) ({ remove(kind.device.id) }) else null,
                    problem = problem,
                    close = ::close,
                )
            } else {
                val name = if (kind is JoinKind.Computer) kind.device.name else stringResource(R.string.your_other_phone)
                when (val now = step) {
                    null -> if (kind is JoinKind.Computer) {
                        Title(stringResource(R.string.computer_signed_in, kind.device.name))
                        Note(stringResource(R.string.type_pair_there, kind.device.name))
                        Primary(stringResource(R.string.add_named, kind.device.name), ::accept)
                        NotNow { model.decline(kind.device.id); close() }
                    } else {
                        Spinner()
                    }
                    JoinStep.Connecting -> {
                        if (newPhone) {
                            Title(stringResource(R.string.open_on_other_phone))
                            Note(stringResource(R.string.lost_other_phone))
                        } else {
                            Title(stringResource(R.string.reaching, name))
                        }
                        Spinner()
                        Cancel(::close)
                    }
                    is JoinStep.Show -> {
                        Title(stringResource(R.string.tap_on_other_phone))
                        Text(now.number, Modifier.testTag("shown-number"), style = Type.mono.copy(fontSize = 52.sp), maxLines = 1)
                        Note(stringResource(R.string.lost_other_phone))
                        Cancel(::close)
                    }
                    is JoinStep.Pick -> {
                        // A computer shows one number. No name beside the numbers: whoever picked it
                        // could have written a number into it.
                        Title(stringResource(R.string.which_number))
                        Note(stringResource(R.string.which_number_note))
                        for (number in now.numbers) {
                            Number(number, !tapped, Modifier.fillMaxWidth()) { tapped = true; joining?.pick(number) }
                        }
                        Cancel(::close)
                    }
                    JoinStep.Confirming -> {
                        if (!newPhone) {
                            Title(stringResource(R.string.now_say_yes, name))
                            Note(stringResource(R.string.type_y_there))
                        }
                        Spinner()
                        Cancel(::close)
                    }
                    is JoinStep.Digits -> {
                        Title(stringResource(R.string.type_this_on))
                        Text(now.digits, Modifier.testTag("digits"), style = Type.mono.copy(fontSize = 64.sp))
                        Note(stringResource(R.string.asks_for_digits))
                        Cancel(::close)
                    }
                    // On a new phone the closing screen follows as soon as the account says so.
                    is JoinStep.Done -> if (newPhone) {
                        Spinner()
                    } else {
                        Checked()
                        Title(stringResource(R.string.is_added, now.name))
                    }
                    is JoinStep.Failed -> {
                        Title(stringResource(if (newPhone) R.string.not_let_in else R.string.not_added))
                        Note(now.text)
                        if (now.again) Primary(stringResource(R.string.try_again), ::start)
                        Plain(stringResource(R.string.close), ::close)
                    }
                }
            }
        }
    }
}

/** A new phone wants in, seen from a phone that is in. */
@Composable
private fun NewPhone(
    // The name as it was when this came up, before anything was dialled.
    name: String,
    step: JoinStep?,
    tapped: Boolean,
    pick: (String) -> Unit,
    notMe: () -> Unit,
    tryAgain: () -> Unit,
    turnAway: () -> Unit,
    /** Takes the phone off the account, once it was turned away. */
    remove: (() -> Unit)?,
    problem: String?,
    close: () -> Unit,
) {
    when (step) {
        null, JoinStep.Connecting, is JoinStep.Pick -> {
            Title(stringResource(R.string.wants_in, name))
            Note(stringResource(R.string.can_open_terminals))
            if (step is JoinStep.Pick) {
                Note(stringResource(R.string.tap_number_it_shows))
                // Two side by side don't fit in large text: a number must stay on one line.
                val columns = if (LocalDensity.current.fontScale > 1.3f) 1 else 2
                for (row in step.numbers.chunked(columns)) {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(Space.s)) {
                        for (number in row) Number(number, !tapped, Modifier.weight(1f)) { pick(number) }
                    }
                }
            } else {
                Spinner()
            }
            val still = remember { Still() }
            // Never the filled button: alone under the spinner, it would be taken for "OK".
            KalaButton(
                stringResource(R.string.not_me),
                { if (still.counts()) notMe() },
                Modifier.fillMaxWidth().testTag("not-me").watched(still),
                kind = ButtonKind.Plain,
                enabled = !tapped,
            )
        }
        JoinStep.Confirming -> {
            Title(stringResource(R.string.letting_in, name))
            Spinner()
            Cancel(close)
        }
        is JoinStep.Done -> {
            Checked()
            Title(stringResource(R.string.is_let_in, name))
            Note(stringResource(R.string.now_tap_done))
        }
        is JoinStep.Failed -> {
            Title(stringResource(R.string.not_let_in))
            Note(step.text)
            if (remove != null) {
                problem?.let { Text(it, style = Type.secondary, color = kala.danger, textAlign = TextAlign.Center) }
                KalaButton(
                    stringResource(R.string.remove_from_account), remove,
                    Modifier.fillMaxWidth().testTag("remove-phone"),
                )
            } else if (step.again) {
                Primary(stringResource(R.string.try_again), tryAgain)
                Plain(stringResource(R.string.not_me), turnAway)
            }
            Plain(stringResource(R.string.close), close)
        }
        is JoinStep.Show, is JoinStep.Digits -> {}
    }
}

/** One of the numbers. A tap on its way as they came up must not pick one. */
@Composable
private fun Number(number: String, enabled: Boolean, modifier: Modifier, pick: () -> Unit) {
    val still = remember(number) { Still() }
    KalaButton(
        number,
        { if (still.counts()) pick() },
        modifier.testTag("number").watched(still),
        kind = ButtonKind.Quiet, enabled = enabled, height = 64.dp,
        style = Type.mono.copy(fontSize = Type.sheetTitle.fontSize),
    )
}

@Composable
private fun Title(text: String) =
    Text(text, Modifier.semantics { heading() }, style = Type.sheetTitle, textAlign = TextAlign.Center)

@Composable
private fun Note(text: String) =
    Text(text, style = Type.body, color = kala.inkSecond, textAlign = TextAlign.Center)

@Composable
private fun Spinner() = CircularProgressIndicator(color = kala.sageText)

@Composable
private fun Checked() = Icon(Icons.Rounded.CheckCircle, null, Modifier.size(56.dp), tint = kala.sageText)

@Composable
private fun Primary(text: String, onClick: () -> Unit) =
    KalaButton(text, onClick, Modifier.fillMaxWidth().testTag("offer-add"))

@Composable
private fun NotNow(onClick: () -> Unit) =
    KalaButton(stringResource(R.string.not_now), onClick, Modifier.fillMaxWidth().testTag("not-now"), kind = ButtonKind.Plain)

@Composable
private fun Plain(text: String, onClick: () -> Unit) =
    KalaButton(text, onClick, Modifier.fillMaxWidth(), kind = ButtonKind.Plain)

@Composable
private fun Cancel(onClick: () -> Unit) = Plain(stringResource(R.string.cancel), onClick)
