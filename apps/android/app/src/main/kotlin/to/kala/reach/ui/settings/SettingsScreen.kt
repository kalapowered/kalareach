// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The few settings there are: the machines, what to be told, the lock before Allow, the size of the
// terminal's text, and about.

package to.kala.reach.ui.settings

import android.os.Build
import androidx.compose.runtime.saveable.rememberSaveable
import android.content.Intent
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.core.app.NotificationManagerCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import to.kala.reach.BuildConfig
import to.kala.reach.R
import to.kala.reach.brand.Brand
import to.kala.reach.design.IconAction
import to.kala.reach.design.PlainRow
import to.kala.reach.design.SectionLabel
import to.kala.reach.design.Space
import to.kala.reach.design.SwitchRow
import to.kala.reach.design.TextAction
import to.kala.reach.design.TitleAndNote
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.push.PushSetup
import to.kala.reach.push.openMakerPage
import to.kala.reach.push.stopsApps
import to.kala.reach.ui.home.PageTitle
import to.kala.reach.ui.rememberNow
import uniffi.kr_core.MachineLink

@Composable
fun SettingsScreen(model: AppModel, modifier: Modifier = Modifier) {
    val p = kala
    val context = LocalContext.current
    val now = rememberNow()
    val prefs = model.prefs
    var allowed by remember { mutableStateOf(NotificationManagerCompat.from(context).areNotificationsEnabled()) }
    // Set while somebody is away in the system's settings, sent there by our own row.
    var sent by rememberSaveable { mutableStateOf(false) }
    LifecycleResumeEffect(Unit) {
        allowed = NotificationManagerCompat.from(context).areNotificationsEnabled()
        // "Not now" at our question put both switches off. Who then allows notifications through
        // this row means to get them.
        if (sent && allowed && !prefs.notifyNeeds && !prefs.notifyFinished) {
            prefs.notifyNeeds = true
            prefs.notifyFinished = true
            PushSetup.refresh(context, model)
        }
        sent = false
        onPauseOrDispose {}
    }
    // Machines that don't have what they need to send notifications, and aren't getting it now.
    val waiting = remember(now) { model.core.pushWaiting().toSet() }
    val settingUp = remember(now) { model.core.pushBusy() }
    val told = allowed && (prefs.notifyNeeds || prefs.notifyFinished)
    val unreached = model.machines.filter { it.machine.id in waiting && !(settingUp && it.link == MachineLink.Connected) }
    val failure = PushSetup.failure
    val never = remember(now) { PushSetup.impossible(context) }
    val stops = remember { stopsApps(Build.MANUFACTURER) }
    fun tryAgain() = PushSetup.refresh(context, model)
    LazyColumn(modifier.testTag("settings"), contentPadding = PaddingValues(bottom = Space.xl)) {
        item { PageTitle(stringResource(R.string.settings)) }

        item { SectionLabel(stringResource(R.string.account)) }
        item {
            PlainRow(Modifier.testTag("settings-account"), onClick = { model.go(Go.Account) }, trailing = { Arrow() }) {
                val email = model.account.email
                if (email == null) {
                    Text(stringResource(R.string.sign_in), style = Type.body, color = p.sageText)
                } else {
                    Text(stringResource(R.string.signed_in_named, email), style = Type.body)
                }
            }
        }

        // The machines themselves are on the first screen.
        item { SectionLabel(stringResource(R.string.machines)) }
        item {
            PlainRow(onClick = { model.go(Go.Pair(scan = true)) }) {
                Text(stringResource(R.string.add_machine), style = Type.body, color = p.sageText)
            }
        }

        item { SectionLabel(stringResource(R.string.notify_me)) }
        // Where nothing can arrive there is nothing to choose, only to know.
        if (never != null) {
            item { PlainRow { TitleAndNote(never, null, p.inkSecond) } }
        }
        if (!allowed) {
            item {
                PlainRow(trailing = {
                    TextAction(
                        stringResource(if (prefs.askedNotifications) R.string.open_settings else R.string.allow_notifications),
                        {
                            if (prefs.askedNotifications) {
                                sent = true
                                context.startActivity(
                                    Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                                        .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName))
                            } else {
                                model.offerNotifications = true
                            }
                        },
                    )
                }) { TitleAndNote(stringResource(R.string.notifications_off), null, p.danger) }
            }
        }
        if (never == null) {
            item {
                SwitchRow(stringResource(R.string.when_needs_me), stringResource(R.string.when_needs_me_note), prefs.notifyNeeds) {
                    prefs.notifyNeeds = it
                    PushSetup.refresh(context, model)
                }
            }
            item {
                SwitchRow(stringResource(R.string.when_finishes), null, prefs.notifyFinished) {
                    prefs.notifyFinished = it
                    PushSetup.refresh(context, model)
                }
            }
        }
        if (never == null && told && failure != null) {
            item {
                PlainRow(trailing = { TextAction(stringResource(R.string.try_again), ::tryAgain) }) {
                    TitleAndNote(failure, null, p.danger)
                }
            }
        } else if (never == null && told) {
            items(unreached, key = { "unreached-${it.machine.id}" }) { card ->
                PlainRow(trailing = if (card.link == MachineLink.Connected) {
                    { TextAction(stringResource(R.string.try_again), ::tryAgain) }
                } else {
                    null
                }) {
                    TitleAndNote(
                        stringResource(R.string.push_waiting, card.machine.name),
                        if (card.link == MachineLink.Connected) null else stringResource(R.string.push_waiting_note),
                        p.inkSecond,
                    )
                }
            }
        }

        if (never == null && told && stops) {
            item {
                PlainRow(trailing = {
                    TextAction(stringResource(R.string.open_settings), { openMakerPage(context, Build.MANUFACTURER) })
                }) { TitleAndNote(stringResource(R.string.maker_title), stringResource(R.string.maker_note)) }
            }
        }

        item { SectionLabel(stringResource(R.string.terminal)) }
        item {
            PlainRow(trailing = {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    IconAction(
                        Icons.Rounded.Remove, stringResource(R.string.smaller), { prefs.terminalTextSize-- },
                        ground = p.fill, size = 48.dp, enabled = prefs.terminalTextSize > Prefs.MIN_TEXT,
                    )
                    Text("${prefs.terminalTextSize}", Modifier.widthIn(min = 40.dp), style = Type.mono, textAlign = TextAlign.Center)
                    IconAction(
                        Icons.Rounded.Add, stringResource(R.string.larger), { prefs.terminalTextSize++ },
                        ground = p.fill, size = 48.dp, enabled = prefs.terminalTextSize < Prefs.MAX_TEXT,
                    )
                }
            }) { TitleAndNote(stringResource(R.string.text_size), null) }
        }

        item { SectionLabel(stringResource(R.string.about)) }
        item {
            Text(
                stringResource(R.string.about_text, BuildConfig.VERSION_NAME),
                Modifier.fillMaxWidth().padding(horizontal = Space.page, vertical = Space.xs),
                style = Type.secondary, color = p.inkSecond,
            )
        }
        for ((label, url) in listOf(R.string.privacy to Brand.PRIVACY, R.string.support to Brand.SUPPORT, R.string.source_code to Brand.SOURCE)) {
            item {
                PlainRow(onClick = { model.openWeb(url) }, trailing = {
                    Icon(Icons.AutoMirrored.Rounded.OpenInNew, null, tint = p.inkThird)
                }) { Text(stringResource(label), style = Type.body) }
            }
        }
        item {
            PlainRow(onClick = { model.go(Go.Licences) }, trailing = { Arrow() }) {
                Text(stringResource(R.string.licences), style = Type.body)
            }
        }
    }
}

@Composable
private fun Arrow() = Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, tint = kala.inkThird)
