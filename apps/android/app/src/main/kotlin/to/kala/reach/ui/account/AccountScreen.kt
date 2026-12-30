// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Signing in with a mailed code, and what is on the account.

package to.kala.reach.ui.account

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.autofill.ContentType
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.contentType
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.PlainRow
import to.kala.reach.design.SectionLabel
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.TitleAndNote
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.JoinKind
import to.kala.reach.model.JoinRequest
import to.kala.reach.model.accountClosed
import to.kala.reach.model.hasOlderPhone
import to.kala.reach.model.newComputers
import to.kala.reach.ui.Confirm
import uniffi.kr_core.HowCut
import uniffi.kr_core.AccountDevice
import uniffi.kr_core.Trouble

/** The room around a text button's word: under text, the word starts where the text does. */
private val underText = Modifier.offset(x = -Space.xs)

@Composable
fun AccountScreen(model: AppModel) {
    val p = kala
    var email by rememberSaveable { mutableStateOf("") }
    var code by rememberSaveable { mutableStateOf("") }
    // The address that a code went to.
    var mailed by rememberSaveable { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    var removing by remember { mutableStateOf<AccountDevice?>(null) }
    // The address of a full account that the code was right for.
    var full by rememberSaveable { mutableStateOf<String?>(null) }
    val account = model.account

    // Seen here, so it doesn't bring the page up again.
    LaunchedEffect(account.warning) {
        if (account.warning != null) model.warned = true
    }

    DisposableEffect(Unit) {
        model.accountShown = true
        onDispose { model.accountClosed() }
    }

    fun run(work: suspend () -> Unit) {
        if (busy) return
        busy = true
        problem = null
        // On the app's own scope: leaving the page must not stop a call half way, with the code spent.
        model.scope.launch {
            try {
                work()
            } catch (e: Trouble) {
                problem = model.words(e)
            }
            busy = false
        }
    }

    fun send() {
        val address = email.trim().lowercase()
        if ('@' !in address) return
        run {
            model.core.sendCode(address)
            mailed = address
        }
    }

    fun signIn(address: String, alone: Boolean = false) = run {
        val signed = try {
            if (alone) model.core.signInAlone(address, code) else model.core.signIn(address, code)
        } catch (e: Trouble.Full) {
            full = address
            return@run
        }
        mailed = null
        code = ""
        // A new phone beside an older one waits for it straight away.
        if (signed.hasOlderPhone && !model.hasMachines) model.join = JoinRequest(JoinKind.Waiting)
    }

    Column(Modifier.fillMaxSize().background(p.ground).statusBarsPadding().imePadding()) {
        Row(Modifier.padding(horizontal = Space.xs), verticalAlignment = Alignment.CenterVertically) {
            IconAction(Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.back), { model.go(Go.Back) })
        }
        LazyColumn(Modifier.weight(1f).testTag("account")) {
            // Signed in or not: a removal that a computer hasn't heard of yet goes on waiting.
            // The computers that a removed phone can still get into.
            fun stillToHear() = items(account.waiting) { left ->
                val line = when (left.how) {
                    HowCut.COMING -> R.string.still_in
                    HowCut.OFF -> R.string.still_in_off
                    HowCut.BY_HAND -> R.string.cut_off_by_hand
                    HowCut.AGAIN -> R.string.still_lets_in
                }
                Column(Modifier.padding(horizontal = Space.page, vertical = Space.s)) {
                    Text(
                        stringResource(line, left.computer, left.phone),
                        style = Type.secondary, color = if (left.how == HowCut.BY_HAND) p.danger else p.inkSecond,
                    )
                    if (left.how == HowCut.AGAIN) {
                        TextAction(stringResource(R.string.hide_this), { model.core.hideWaiting(left) }, underText)
                    }
                }
            }
            item {
                Text(
                    stringResource(R.string.account),
                    Modifier.padding(horizontal = Space.page).semantics { heading() }, style = Type.pageTitle,
                )
            }
            account.warning?.let { words ->
                item {
                    Column(Modifier.padding(horizontal = Space.page, vertical = Space.s)) {
                        Text(words, style = Type.body, color = p.danger)
                        TextAction(stringResource(R.string.hide_this), {
                            model.core.dismissWarning()
                            model.warned = false
                        }, underText)
                    }
                }
            }
            val address = account.email
            if (address == null) {
                item {
                    Column(Modifier.padding(horizontal = Space.page, vertical = Space.m)) {
                        Text(stringResource(R.string.account_why), style = Type.body, color = p.inkSecond)
                        // Under the field: further down the keyboard would cover it.
                        val said: (@Composable () -> Unit)? = problem?.let { { Text(it, style = Type.secondary) } }
                        val to = mailed
                        if (to == null) {
                            OutlinedTextField(
                                email, { email = it },
                                Modifier.fillMaxWidth().padding(top = Space.m)
                                    .semantics { contentType = ContentType.EmailAddress }.testTag("account-email"),
                                label = { Text(stringResource(R.string.email_address)) },
                                isError = problem != null, supportingText = said,
                                singleLine = true,
                                // Some keyboards "correct" a name in an address too.
                                keyboardOptions = KeyboardOptions(
                                    autoCorrectEnabled = false, keyboardType = KeyboardType.Email, imeAction = ImeAction.Send,
                                ),
                                keyboardActions = KeyboardActions(onSend = { send() }),
                            )
                            KalaButton(
                                stringResource(R.string.send_me_a_code), ::send,
                                Modifier.fillMaxWidth().padding(top = Space.m).testTag("send-code"),
                                enabled = !busy && '@' in email,
                            )
                        } else {
                            Text(stringResource(R.string.mailed_to, to), Modifier.padding(top = Space.m), style = Type.bodyStrong)
                            // Somebody comes back from their mail and types: the field waits for it.
                            val typing = remember { FocusRequester() }
                            LaunchedEffect(to) { typing.requestFocus() }
                            OutlinedTextField(
                                code, { code = it },
                                Modifier.fillMaxWidth().padding(top = Space.s).focusRequester(typing)
                                    .semantics { contentType = ContentType.SmsOtpCode }.testTag("account-code"),
                                label = { Text(stringResource(R.string.six_digit_code)) },
                                isError = problem != null, supportingText = said,
                                textStyle = Type.mono, singleLine = true,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = ImeAction.Done),
                                keyboardActions = KeyboardActions(onDone = { signIn(to) }),
                            )
                            KalaButton(
                                stringResource(R.string.sign_in), { signIn(to) },
                                Modifier.fillMaxWidth().padding(top = Space.m).testTag("sign-in"),
                                enabled = !busy && code.count { it.isDigit() } >= 6,
                            )
                            TextAction(stringResource(R.string.another_address), {
                                mailed = null
                                code = ""
                                problem = null
                            }, underText)
                        }
                    }
                }
                stillToHear()
            } else {
                item { SectionLabel(stringResource(R.string.signed_in_as)) }
                item { PlainRow { Text(address, style = Type.body) } }
                stillToHear()
                if (account.signingOut) {
                    item {
                        Text(
                            stringResource(R.string.signs_out_later),
                            Modifier.padding(horizontal = Space.page, vertical = Space.s),
                            style = Type.body, color = p.inkSecond,
                        )
                    }
                    return@LazyColumn
                }
                val computers = account.devices.filter { it.computer }
                item { SectionLabel(stringResource(R.string.computers)) }
                if (computers.isEmpty()) {
                    item {
                        Text(
                            stringResource(if (account.looking) R.string.looking else R.string.no_computers_yet),
                            Modifier.padding(horizontal = Space.page, vertical = Space.s),
                            style = Type.body, color = p.inkSecond,
                        )
                    }
                }
                items(computers, key = { "c-${it.id}" }) { device -> Device(model, device) { removing = device } }
                val phones = account.devices.filter { !it.computer }
                if (phones.isNotEmpty()) {
                    item { SectionLabel(stringResource(R.string.phones)) }
                    items(phones, key = { "p-${it.id}" }) { device -> Device(model, device) { removing = device } }
                    if (model.hasOlderPhone && (!model.hasMachines || model.newComputers.isNotEmpty())) {
                        item {
                            PlainRow(
                                Modifier.testTag("wait-to-be-added"),
                                onClick = { model.join = JoinRequest(JoinKind.Waiting) },
                            ) { Text(stringResource(R.string.let_this_phone_in), style = Type.body, color = p.sageText) }
                        }
                    }
                }
                item { HorizontalDivider(Modifier.padding(top = Space.m), color = p.lineSoft) }
                item { AccountEnd(model) }
                problem?.let { text ->
                    item { Text(text, Modifier.padding(horizontal = Space.page), style = Type.secondary, color = p.danger) }
                }
            }
        }
    }

    removing?.let { device ->
        val note = if (device.computer) R.string.remove_from_account_note else R.string.remove_phone_note
        Confirm(
            stringResource(R.string.remove_named_ask, device.name),
            stringResource(note),
            stringResource(R.string.remove),
            onDismiss = { removing = null },
        ) { run { model.core.removeDevice(device.id) } }
    }
    full?.let { address ->
        Confirm(
            stringResource(R.string.account_full),
            stringResource(R.string.account_full_note),
            stringResource(R.string.sign_others_out),
            onDismiss = { full = null },
        ) { signIn(address, alone = true) }
    }
}

/** Sign out and Delete account, side by side, at the end of the account page. */
@Composable
private fun AccountEnd(model: AppModel) {
    val p = kala
    var deleting by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }

    // Said here: the pages that these sit on have no line of their own for it.
    fun end(work: suspend () -> Unit) {
        problem = null
        model.scope.launch {
            try {
                work()
            } catch (e: Trouble) {
                problem = model.words(e)
            }
        }
    }

    Column {
        PlainRow(Modifier.testTag("sign-out"), onClick = { end { model.core.signOut() } }) {
            TitleAndNote(stringResource(R.string.sign_out), stringResource(R.string.sign_out_note))
        }
        PlainRow(Modifier.testTag("delete-account"), onClick = { deleting = true }) {
            Text(stringResource(R.string.delete_account), style = Type.body, color = p.danger)
        }
        problem?.let { Text(it, Modifier.padding(horizontal = Space.page), style = Type.secondary, color = p.danger) }
    }
    if (deleting) {
        Confirm(
            stringResource(R.string.delete_account_ask),
            stringResource(R.string.delete_account_note),
            stringResource(R.string.delete_account),
            onDismiss = { deleting = false },
        ) { end { model.core.deleteAccount() } }
    }
}

@Composable
private fun Device(model: AppModel, device: AccountDevice, remove: () -> Unit) {
    val p = kala
    // TalkBack says which device a button is for.
    val add = stringResource(R.string.add_named, device.name)
    val take = stringResource(R.string.remove_named, device.name)
    // With large text the buttons go under the name, so that the name stays whole.
    val under = LocalDensity.current.fontScale > 1.3f
    val actions: @Composable () -> Unit = {
        Row(if (under) underText else Modifier) {
            if (device.heldBack) {
                Text(stringResource(R.string.wait_minutes), style = Type.secondary, color = p.inkThird)
            } else if (!device.here && (device.computer || device.newer)) {
                TextAction(stringResource(R.string.add), {
                    val kind = if (device.computer) JoinKind.Computer(device) else JoinKind.NewPhone(device)
                    model.join = JoinRequest(kind)
                }, Modifier.testTag("add-${device.name}").semantics { contentDescription = add })
            }
            TextAction(
                stringResource(R.string.remove), remove,
                Modifier.semantics { contentDescription = take }, color = p.danger,
            )
        }
    }
    val beside: (@Composable RowScope.() -> Unit)? = if (under) null else { { actions() } }
    PlainRow(trailing = beside) {
        Column {
            val into = device.getsInto.joinToString().takeIf { it.isNotEmpty() }
            val note = listOfNotNull(
                if (device.here) stringResource(R.string.added) else null,
                into?.let { stringResource(R.string.can_get_into, it) },
            )
            TitleAndNote(device.name, note.joinToString("\n").ifEmpty { null })
            if (under) actions()
        }
    }
}
