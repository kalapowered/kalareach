// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Tells the machines where to send pushes: this phone's messaging token while notifications are
// allowed and wanted, and nothing otherwise.

package to.kala.reach.push

import android.content.Context
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.app.NotificationManagerCompat
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.model.AppModel
import to.kala.reach.model.troubleWords
import uniffi.kr_core.PushToken

object PushSetup {
    /** Why this phone isn't registered, in words for the person, or nothing. */
    var failure by mutableStateOf<String?>(null)
        private set

    /** Google has been asked for this phone's address, or what it gave is being registered. */
    var busy = false
        private set

    fun refresh(context: Context, model: AppModel) {
        // Before the first machine is paired nobody has been asked, and nothing is registered.
        if (!model.prefs.askedNotifications) return
        if (!wanted(context, model)) {
            model.scope.launch { set(context, model, null) }
            return
        }
        // A build without the messaging settings has no pushes.
        if (FirebaseApp.getApps(context).isEmpty()) return
        busy = true
        FirebaseMessaging.getInstance().token
            // Pushes may have been switched off while the token was fetched.
            .addOnSuccessListener {
                if (wanted(context, model)) model.scope.launch { set(context, model, PushToken.Fcm(it)) } else busy = false
            }
            // Never the token itself in the log.
            .addOnFailureListener {
                busy = false
                failure = context.getString(R.string.no_push_address)
                Log.w("kalareach", "no messaging token: ${it.message}")
            }
    }

    /** The messaging service handed out a new token. */
    suspend fun renew(context: Context, model: AppModel, token: String) {
        if (model.prefs.askedNotifications && wanted(context, model)) set(context, model, PushToken.Fcm(token))
    }

    private fun wanted(context: Context, model: AppModel) =
        (model.prefs.notifyNeeds || model.prefs.notifyFinished) && NotificationManagerCompat.from(context).areNotificationsEnabled()

    private suspend fun set(context: Context, model: AppModel, token: PushToken?) {
        busy = true
        runCatching {
            // A computer is told that this phone wants no word of finished work, so that it sends none.
            if (token != null && model.core.notifiesFinished() != model.prefs.notifyFinished) {
                model.core.setNotifyFinished(model.prefs.notifyFinished)
            }
            model.core.setPushToken(token)
        }
            .onSuccess {
                failure = null
                Log.i("kalareach", if (token == null) "pushes off" else "pushes on")
            }
            .onFailure {
                failure = if (token == null) null else troubleWords(it) ?: context.getString(R.string.didnt_work)
                Log.w("kalareach", "could not tell the machines where to push: ${it.message}")
            }
        busy = false
    }
}
