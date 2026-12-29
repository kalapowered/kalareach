// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Tells the machines where to send pushes: this phone's messaging token while notifications are
// allowed and wanted, and nothing otherwise.

package to.kala.reach.push

import android.content.Context
import android.util.Log
import androidx.core.app.NotificationManagerCompat
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging
import kotlinx.coroutines.launch
import to.kala.reach.model.AppModel
import uniffi.kr_core.PushToken

object PushSetup {
    fun refresh(context: Context, model: AppModel) {
        // Before the first machine is paired nobody has been asked, and nothing is registered.
        if (!model.prefs.askedNotifications) return
        val wanted = model.prefs.notifyNeeds || model.prefs.notifyFinished
        if (!wanted || !NotificationManagerCompat.from(context).areNotificationsEnabled()) {
            set(model, null)
            return
        }
        // A build without the messaging settings has no pushes.
        if (FirebaseApp.getApps(context).isEmpty()) return
        FirebaseMessaging.getInstance().token
            .addOnSuccessListener { set(model, PushToken.Fcm(it)) }
            // Never the token itself in the log.
            .addOnFailureListener { Log.w("kalareach", "no messaging token: ${it.message}") }
    }

    private fun set(model: AppModel, token: PushToken?) {
        model.scope.launch {
            runCatching { model.core.setPushToken(token) }
                .onSuccess { Log.i("kalareach", if (token == null) "pushes off" else "pushes on") }
                .onFailure { Log.w("kalareach", "could not tell the machines where to push: ${it.message}") }
        }
    }
}
