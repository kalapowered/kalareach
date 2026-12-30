// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread
import to.kala.reach.ReachApp
import to.kala.reach.model.onMain

/**
 * The pushes that Play services hands on. Data messages only: the app opens each note and writes the
 * notification itself. The manifest asks the sender for a permission that only Google's services hold.
 */
class PushReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != "com.google.android.c2dm.intent.RECEIVE") return
        if (isOrderedBroadcast) resultCode = Activity.RESULT_OK
        // Other kinds say that Google dropped messages or has done with one.
        val kind = intent.getStringExtra("message_type")
        if (kind != null && kind != "gcm") return
        val data = intent.extras ?: return
        // Opening a note takes the core, which is too slow for the main thread. Android stops an app
        // that holds a broadcast for ten seconds, so it is let go before that.
        val pending = goAsync()
        val open = AtomicBoolean(true)
        val finish = Runnable { if (open.getAndSet(false)) pending.finish() }
        Handler(Looper.getMainLooper()).postDelayed(finish, 8_000)
        thread {
            try {
                arrived(context.applicationContext, data)
            } finally {
                finish.run()
            }
        }
    }

    private fun arrived(context: Context, data: Bundle) {
        data.getString("kr_joined")?.let { kind ->
            // Looks at once if the app is up; the person opens it otherwise.
            onMain {
                runCatching {
                    val model = (context as ReachApp).model(null)
                    model.attempt { model.core.refreshAccount() }
                }
            }
            Notifications.joined(context, kind, push = data.getString("id") ?: kind)
            return
        }
        val sealed = data.getString("kr") ?: return
        Log.i("kalareach", "push received")
        val push = data.getString("id") ?: sealed.takeLast(24)
        // Read as Firebase's own library reads it, which takes a number or its digits.
        @Suppress("DEPRECATION")
        val handed = data.get("google.sent_time")?.toString()?.toLongOrNull() ?: 0
        Notifications.show(context, sealed, push, loud = data.getString("loud") != "0", handed)
    }
}
