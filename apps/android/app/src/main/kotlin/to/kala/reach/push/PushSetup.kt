// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Tells the machines where to send pushes: this phone's messaging token while notifications are
// allowed and wanted, and nothing otherwise.

package to.kala.reach.push

import android.content.Context
import android.text.format.DateUtils
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.app.NotificationManagerCompat
import kotlinx.coroutines.launch
import to.kala.reach.BuildConfig
import to.kala.reach.R
import to.kala.reach.model.AppModel
import to.kala.reach.model.Prefs
import to.kala.reach.model.troubleWords
import uniffi.kr_core.PushToken

object PushSetup {
    /** Why this phone isn't registered, in words for the person, or nothing. */
    var failure by mutableStateOf<String?>(null)
        private set

    /** Google has been asked for this phone's address, or what it gave is being registered. */
    var busy = false
        private set

    /** Why no notification can ever reach this phone, in words for the person, or nothing. */
    fun impossible(context: Context): String? = when {
        !PlayServices.configured -> context.getString(R.string.push_not_built)
        !PlayServices.present(context) -> context.getString(R.string.push_no_play_services)
        else -> null
    }

    fun refresh(context: Context, model: AppModel) {
        // Before the first machine is paired nobody has been asked, and nothing is registered.
        if (!model.prefs.askedNotifications) return
        if (!wanted(context, model)) {
            model.scope.launch { set(context, model, null) }
            return
        }
        // A build without the messaging settings has no pushes.
        if (!PlayServices.configured) return
        busy = true
        model.scope.launch {
            val address = address(context, model.prefs)
            when {
                // Pushes may have been switched off while the address was fetched.
                !wanted(context, model) -> busy = false
                address != null -> set(context, model, PushToken.Fcm(address))
                else -> {
                    busy = false
                    failure = context.getString(R.string.no_push_address)
                }
            }
        }
    }

    /**
     * This phone's address. Google is asked once a day and after an update, as each question goes over
     * the network; in between, and whenever it can't say, the last answer stands. Not so without Play
     * services: nothing would arrive there, and the person has to hear of that.
     */
    private suspend fun address(context: Context, prefs: Prefs): String? {
        val present = PlayServices.present(context)
        // Once it is back it gets asked at once: after being switched off it waits for that to connect.
        if (!present) prefs.pushAddressAt = 0
        val known = prefs.pushAddress.takeIf { present }
        val since = System.currentTimeMillis() - prefs.pushAddressAt
        if (known != null && prefs.pushAddressBuild == BuildConfig.VERSION_CODE && since in 0 until DateUtils.DAY_IN_MILLIS) {
            return known
        }
        return runCatching { PlayServices.address(context) }
            .onSuccess {
                prefs.pushAddress = it
                prefs.pushAddressAt = System.currentTimeMillis()
                prefs.pushAddressBuild = BuildConfig.VERSION_CODE
            }
            // Never the address itself in the log.
            .onFailure { Log.w("kalareach", "no push address: ${it.message}") }
            .getOrDefault(known)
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
