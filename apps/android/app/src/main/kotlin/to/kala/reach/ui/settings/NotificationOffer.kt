// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Asking to be allowed to notify, once, when the first machine has been paired.

package to.kala.reach.ui.settings

import android.Manifest
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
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

@Composable
fun NotificationOffer(model: AppModel) {
    val p = kala
    val context = LocalContext.current
    fun done() {
        model.prefs.askedNotifications = true
        model.offerNotifications = false
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        done()
        PushSetup.refresh(context, model)
    }
    ModalBottomSheet(onDismissRequest = ::done, sheetState = rememberModalBottomSheetState(), containerColor = p.sheet) {
        Column(Modifier.navigationBarsPadding().padding(horizontal = Space.page).testTag("notification-offer")) {
            Text(stringResource(R.string.notify_title), Modifier.semantics { heading() }, style = Type.sheetTitle)
            Text(
                stringResource(R.string.notify_why), Modifier.padding(top = Space.xs, bottom = Space.l),
                style = Type.body, color = p.inkSecond,
            )
            KalaButton(stringResource(R.string.allow_notifications), {
                if (Build.VERSION.SDK_INT >= 33) {
                    ask.launch(Manifest.permission.POST_NOTIFICATIONS)
                } else {
                    done()
                    PushSetup.refresh(context, model)
                }
            }, Modifier.fillMaxWidth().testTag("allow-notifications"))
            KalaButton(stringResource(R.string.not_now), ::done, Modifier.fillMaxWidth(), kind = ButtonKind.Plain, height = Space.xl + Space.m)
        }
    }
}
