// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Asking to be allowed to notify, once, when the first machine has been paired.

package to.kala.reach.ui.settings

import androidx.compose.material.icons.rounded.NotificationsOff
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.remember
import to.kala.reach.design.KalaSheet
import androidx.compose.ui.unit.dp
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.Alignment
import androidx.compose.material3.Icon
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.Icons
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import android.Manifest
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.push.PushSetup

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NotificationOffer(model: AppModel) {
    val p = kala
    val context = LocalContext.current
    fun done() {
        model.prefs.askedNotifications = true
        model.offerNotifications = false
    }
    // A no, also on Android 12, where notifications are on until somebody says otherwise.
    fun notNow() {
        model.prefs.notifyNeeds = false
        model.prefs.notifyFinished = false
        done()
        PushSetup.refresh(context, model)
    }
    // Where nothing can arrive, the offer would be a promise: say so instead, and switch nothing.
    val never = remember { PushSetup.impossible(context) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        done()
        PushSetup.refresh(context, model)
    }
    // Open in full: with large text half a screen would hide the way to say no.
    KalaSheet(onDismiss = { if (never == null) notNow() else done() }, state = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(
            Modifier.navigationBarsPadding().fillMaxWidth().padding(horizontal = Space.page).testTag("notification-offer"),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            // The words give way on a low screen; the buttons stay in reach.
            Column(
                Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                val bell = if (never == null) Icons.Rounded.NotificationsActive else Icons.Rounded.NotificationsOff
                Icon(bell, null, Modifier.padding(vertical = Space.xs).size(40.dp), tint = p.amberText)
                Text(
                    stringResource(if (never == null) R.string.notify_title else R.string.notify_never),
                    Modifier.padding(top = Space.xs).semantics { heading() },
                    style = Type.sheetTitle, textAlign = TextAlign.Center,
                )
                Text(
                    never ?: stringResource(R.string.notify_why), Modifier.padding(top = Space.xs, bottom = Space.l),
                    style = Type.body, color = p.inkSecond, textAlign = TextAlign.Center,
                )
            }
            if (never != null) {
                KalaButton(stringResource(R.string.ok), ::done, Modifier.fillMaxWidth().padding(bottom = Space.s))
                return@Column
            }
            KalaButton(stringResource(R.string.allow_notifications), {
                if (Build.VERSION.SDK_INT >= 33) {
                    ask.launch(Manifest.permission.POST_NOTIFICATIONS)
                } else {
                    done()
                    PushSetup.refresh(context, model)
                }
            }, Modifier.fillMaxWidth().testTag("allow-notifications"))
            KalaButton(stringResource(R.string.not_now), ::notNow, Modifier.fillMaxWidth(), kind = ButtonKind.Plain, height = Space.xl + Space.m)
        }
    }
}
