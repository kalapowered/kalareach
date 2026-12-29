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
        if (!wanted(context, model)) {
            model.scope.launch { set(model, null) }
            return
        }
        // A build without the messaging settings has no pushes.
        if (FirebaseApp.getApps(context).isEmpty()) return
        FirebaseMessaging.getInstance().token
            // Pushes may have been switched off while the token was fetched.
            .addOnSuccessListener { if (wanted(context, model)) model.scope.launch { set(model, PushToken.Fcm(it)) } }
            // Never the token itself in the log.
            .addOnFailureListener { Log.w("kalareach", "no messaging token: ${it.message}") }
    }

    /** The messaging service handed out a new token. */
    suspend fun renew(context: Context, model: AppModel, token: String) {
        if (model.prefs.askedNotifications && wanted(context, model)) set(model, PushToken.Fcm(token))
    }

    private fun wanted(context: Context, model: AppModel) =
        (model.prefs.notifyNeeds || model.prefs.notifyFinished) && NotificationManagerCompat.from(context).areNotificationsEnabled()

    private suspend fun set(model: AppModel, token: PushToken?) {
        runCatching { model.core.setPushToken(token) }
            .onSuccess { Log.i("kalareach", if (token == null) "pushes off" else "pushes on") }
            .onFailure { Log.w("kalareach", "could not tell the machines where to push: ${it.message}") }
    }
}
