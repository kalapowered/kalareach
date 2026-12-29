// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Adding a computer or a phone of the account: the other screen shows a number, the person taps the
// same one here. Also the other way round, when this is the new phone.

package to.kala.reach.ui.account

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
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
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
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

@Composable
fun JoinSheet(model: AppModel, request: JoinRequest) {
    var step by remember(request) { mutableStateOf<JoinStep?>(null) }
    var joining by remember(request) { mutableStateOf<Joining?>(null) }
    // Which try this is, so that a late word of an earlier one is not shown.
    var attempt by remember(request) { mutableStateOf(0) }
    var tapped by remember(request) { mutableStateOf(false) }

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
            JoinKind.Waiting -> model.core.waitToBeAdded(relay)
        }
    }

    // Once the person said yes, the sheet is theirs: nothing else moves it aside.
    fun accept() {
        model.join = request.copy(offered = false)
    }

    LaunchedEffect(request) {
        if (request.offered) return@LaunchedEffect
        // Made again by the system, the screen has lost its comparison, and the computer gives one
        // for each `kr pair`. Starting another by itself would only fail.
        if (model.started === request) return@LaunchedEffect close()
        model.started = request
        start()
    }
    DisposableEffect(request) { onDispose { joining?.stop() } }
    // While numbers show, nothing comes up over them and nothing behind them can be read: a name
    // there, or in a notification, could have a number written into it.
    val comparing = step is JoinStep.Pick || step is JoinStep.Confirming || step is JoinStep.Digits
    DisposableEffect(comparing) {
        Notifications.quiet = comparing
        onDispose { Notifications.quiet = false }
    }
    LaunchedEffect(step) {
        if (step is JoinStep.Done) {
            delay(1_600)
            close()
        }
    }

    val other = when (val kind = request.kind) {
        is JoinKind.Computer -> kind.device.name
        is JoinKind.NewPhone -> kind.device.name
        JoinKind.Waiting -> stringResource(R.string.your_other_phone)
    }

    KalaSheet(onDismiss = ::close, state = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(
            Modifier.navigationBarsPadding().fillMaxWidth()
                .then(if (comparing) Modifier.fillMaxHeight() else Modifier)
                .padding(horizontal = Space.page).padding(bottom = Space.l).testTag("join"),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(Space.m),
        ) {
            when (val now = step) {
                null -> when (val kind = request.kind) {
                    is JoinKind.Computer -> {
                        Title(stringResource(R.string.computer_signed_in, kind.device.name))
                        Note(stringResource(R.string.type_pair_there, kind.device.name))
                        Primary(stringResource(R.string.add_named, kind.device.name), ::accept)
                        NotNow { model.decline(kind.device.id); close() }
                    }
                    is JoinKind.NewPhone -> {
                        Title(stringResource(R.string.is_it_yours, kind.device.name))
                        Note(stringResource(R.string.is_it_yours_note))
                        Primary(stringResource(R.string.let_it_in), ::accept)
                        NotNow { model.decline(kind.device.id); close() }
                    }
                    JoinKind.Waiting -> CircularProgressIndicator(color = kala.sageText)
                }
                JoinStep.Connecting -> {
                    if (request.kind == JoinKind.Waiting) {
                        Title(stringResource(R.string.open_on_other_phone))
                        Note(stringResource(R.string.open_on_other_phone_note))
                    } else {
                        Title(stringResource(R.string.reaching, other))
                    }
                    CircularProgressIndicator(color = kala.sageText)
                    Cancel(::close)
                }
                is JoinStep.Pick -> {
                    // A computer shows one number. Two phones show three each, with one in common. No
                    // name beside the numbers: whoever picked it could have written a number into it.
                    if (request.kind is JoinKind.Computer) {
                        Title(stringResource(R.string.which_number))
                        Note(stringResource(R.string.which_number_note))
                    } else {
                        Title(stringResource(R.string.number_on_both))
                        Note(stringResource(R.string.number_on_both_note))
                    }
                    for (number in now.numbers) {
                        // One in three is right: a tap on its way as they came up must not pick one.
                        val still = remember(number) { Still() }
                        KalaButton(
                            number,
                            {
                                if (still.counts()) {
                                    tapped = true
                                    joining?.pick(number)
                                }
                            },
                            Modifier.fillMaxWidth().testTag("number").watched(still),
                            kind = ButtonKind.Quiet, enabled = !tapped, height = 64.dp,
                            style = Type.mono.copy(fontSize = Type.pageTitle.fontSize),
                        )
                    }
                    Cancel(::close)
                }
                JoinStep.Confirming -> {
                    val computer = request.kind is JoinKind.Computer
                    Title(stringResource(if (computer) R.string.now_say_yes else R.string.now_tap_it, other))
                    Note(stringResource(if (computer) R.string.type_y_there else R.string.same_number))
                    CircularProgressIndicator(color = kala.sageText)
                    Cancel(::close)
                }
                is JoinStep.Digits -> {
                    Title(stringResource(R.string.type_this_on))
                    Text(now.digits, Modifier.testTag("digits"), style = Type.mono.copy(fontSize = 64.sp))
                    Note(stringResource(R.string.asks_for_digits))
                    Cancel(::close)
                }
                is JoinStep.Done -> {
                    Icon(Icons.Rounded.CheckCircle, null, Modifier.size(56.dp), tint = kala.sageText)
                    Title(
                        if (request.kind == JoinKind.Waiting) stringResource(R.string.this_phone_is_in)
                        else stringResource(R.string.is_added, now.name),
                    )
                }
                is JoinStep.Failed -> {
                    Title(stringResource(R.string.not_added))
                    Note(now.text)
                    if (now.again) Primary(stringResource(R.string.try_again), ::start)
                    KalaButton(stringResource(R.string.close), ::close, Modifier.fillMaxWidth(), kind = ButtonKind.Plain)
                }
            }
        }
    }
}

@Composable
private fun Title(text: String) =
    Text(text, Modifier.semantics { heading() }, style = Type.sheetTitle, textAlign = TextAlign.Center)

@Composable
private fun Note(text: String) =
    Text(text, style = Type.body, color = kala.inkSecond, textAlign = TextAlign.Center)

@Composable
private fun Primary(text: String, onClick: () -> Unit) =
    KalaButton(text, onClick, Modifier.fillMaxWidth().testTag("offer-add"))

@Composable
private fun NotNow(onClick: () -> Unit) =
    KalaButton(stringResource(R.string.not_now), onClick, Modifier.fillMaxWidth().testTag("not-now"), kind = ButtonKind.Plain)

@Composable
private fun Cancel(onClick: () -> Unit) =
    KalaButton(stringResource(R.string.cancel), onClick, Modifier.fillMaxWidth(), kind = ButtonKind.Plain)
