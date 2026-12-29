// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The few settings there are: the machines, what to be told, the lock before Allow, the size of the
// terminal's text, and about.

package to.kala.reach.ui.settings

import android.content.Intent
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Switch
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
import androidx.compose.ui.semantics.Role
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
import to.kala.reach.design.TextAction
import to.kala.reach.design.TitleAndNote
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.ui.home.PageTitle
import to.kala.reach.ui.home.machineStanding
import to.kala.reach.ui.rememberNow

@Composable
fun SettingsScreen(model: AppModel, modifier: Modifier = Modifier) {
    val p = kala
    val context = LocalContext.current
    val now = rememberNow()
    val prefs = model.prefs
    var allowed by remember { mutableStateOf(NotificationManagerCompat.from(context).areNotificationsEnabled()) }
    LifecycleResumeEffect(Unit) {
        allowed = NotificationManagerCompat.from(context).areNotificationsEnabled()
        onPauseOrDispose {}
    }
    LazyColumn(modifier.testTag("settings"), contentPadding = PaddingValues(bottom = Space.xl)) {
        item { PageTitle(stringResource(R.string.settings)) }

        item { SectionLabel(stringResource(R.string.machines)) }
        items(model.machines, key = { it.machine.id }) { card ->
            PlainRow(onClick = { model.go(Go.Machine(card.machine.id)) }, trailing = { Arrow() }) {
                TitleAndNote(card.machine.name, machineStanding(card, now))
            }
            HorizontalDivider(Modifier.padding(start = Space.page), color = p.lineSoft)
        }
        item {
            PlainRow(onClick = { model.go(Go.Pair(scan = true)) }) {
                Text(stringResource(R.string.add_machine), style = Type.body, color = p.sageText)
            }
        }

        item { SectionLabel(stringResource(R.string.notify_me)) }
        if (!allowed) {
            item {
                PlainRow(trailing = {
                    TextAction(
                        stringResource(if (prefs.askedNotifications) R.string.open_settings else R.string.allow_notifications),
                        {
                            if (prefs.askedNotifications) {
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
        item {
            Toggle(stringResource(R.string.when_needs_me), stringResource(R.string.when_needs_me_note), prefs.notifyNeeds) {
                prefs.notifyNeeds = it
            }
        }
        item { Toggle(stringResource(R.string.when_finishes), null, prefs.notifyFinished) { prefs.notifyFinished = it } }

        item { SectionLabel(stringResource(R.string.safety)) }
        item {
            Toggle(stringResource(R.string.unlock_before_allow), stringResource(R.string.unlock_before_allow_note), prefs.unlockBeforeAllow) {
                prefs.unlockBeforeAllow = it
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

@Composable
private fun Toggle(title: String, note: String?, on: Boolean, change: (Boolean) -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(on, role = Role.Switch, onValueChange = change)
            .heightIn(min = 56.dp)
            .padding(horizontal = Space.page, vertical = Space.xs),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(Space.m),
    ) {
        androidx.compose.foundation.layout.Box(Modifier.weight(1f)) { TitleAndNote(title, note) }
        Switch(on, null)
    }
}
