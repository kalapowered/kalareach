// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import android.util.Log
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import to.kala.reach.ReachApp
import to.kala.reach.model.onMain

/** Data messages only: the app opens each note and writes the notification itself. */
class PushService : FirebaseMessagingService() {
    override fun onMessageReceived(message: RemoteMessage) {
        val sealed = message.data["kr"] ?: return
        Log.i("kalareach", "push received")
        val push = message.data["id"] ?: sealed.takeLast(24)
        Notifications.show(this, sealed, push, loud = message.data["loud"] != "0")
    }

    override fun onNewToken(token: String) {
        onMain {
            val app = application as ReachApp
            PushSetup.refresh(app, app.model(null))
        }
    }
}
