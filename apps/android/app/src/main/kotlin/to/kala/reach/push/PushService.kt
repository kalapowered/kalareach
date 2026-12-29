// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import android.util.Log
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import to.kala.reach.ReachApp
import to.kala.reach.model.onMain

/** Data messages only: the app opens each note and writes the notification itself. */
class PushService : FirebaseMessagingService() {
    override fun onMessageReceived(message: RemoteMessage) {
        message.data["kr_joined"]?.let { kind ->
            // Looks at once if the app is up; the person opens it otherwise.
            onMain {
                runCatching {
                    val model = (application as ReachApp).model(null)
                    model.attempt { model.core.refreshAccount() }
                }
            }
            Notifications.joined(this, kind, message.data["kr_name"], push = message.data["id"] ?: kind)
            return
        }
        val sealed = message.data["kr"] ?: return
        Log.i("kalareach", "push received")
        val push = message.data["id"] ?: sealed.takeLast(24)
        Notifications.show(this, sealed, push, loud = message.data["loud"] != "0")
    }

    override fun onNewToken(token: String) {
        val app = application as ReachApp
        // Waited for here: the system may end the app as soon as this returns. What fails, for
        // instance with the keys still locked, is tried again when the app is next opened.
        runBlocking {
            withTimeoutOrNull(15_000) {
                runCatching { PushSetup.renew(app, withContext(Dispatchers.Main.immediate) { app.model(null) }, token) }
            }
        }
    }
}
