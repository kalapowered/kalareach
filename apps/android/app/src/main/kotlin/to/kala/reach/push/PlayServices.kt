// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Google Play services gives this phone its address for pushes through a service that any app can
// bind, the way Google's own messaging library asks it, so that no Google library is in the app. The
// pushes themselves come to PushReceiver.

package to.kala.reach.push

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.RemoteException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull
import to.kala.reach.BuildConfig

object PlayServices {
    private const val PACKAGE = "com.google.android.gms"

    /** Whether this build has the sender id that a push address is asked for. */
    val configured = BuildConfig.GCM_SENDER.isNotEmpty()

    /** Whether Play services is on this phone and switched on. Without it no push arrives. */
    fun present(context: Context): Boolean =
        runCatching { context.packageManager.getApplicationInfo(PACKAGE, 0).enabled }.getOrDefault(false)

    /** This phone's address. */
    suspend fun address(context: Context): String {
        // A screen that goes away must not take the connection with it.
        val app = context.applicationContext
        val answer = CompletableDeferred<String>()
        fun failed(why: String) = answer.completeExceptionally(IllegalStateException(why))
        val replies = Messenger(Handler(Looper.getMainLooper()) { message ->
            // A first word only says that the question arrived.
            if (!message.data.getBoolean("ack")) {
                val data = message.data.getBundle("data")
                val address = data?.getString("registration_id")?.let(::bare)
                if (address.isNullOrEmpty()) failed(data?.getString("error") ?: "no address") else answer.complete(address)
            }
            true
        })
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                val question = Message.obtain()
                // A request that wants an answer, and its number on this connection.
                question.what = 1
                question.arg1 = 1
                question.replyTo = replies
                question.data = Bundle().apply {
                    putString("pkg", app.packageName)
                    putBoolean("oneWay", false)
                    putBundle("data", Bundle().apply {
                        for (key in listOf("sender", "subscription", "subtype")) putString(key, BuildConfig.GCM_SENDER)
                        putString("scope", "GCM")
                    })
                }
                try {
                    Messenger(service).send(question)
                } catch (e: RemoteException) {
                    failed("Google Play services went away")
                }
            }

            override fun onServiceDisconnected(name: ComponentName) {
                failed("Google Play services went away")
            }

            override fun onBindingDied(name: ComponentName) {
                failed("Google Play services went away")
            }

            override fun onNullBinding(name: ComponentName) {
                failed("Google Play services takes no requests")
            }
        }
        val service = Intent("com.google.android.c2dm.intent.REGISTER").setPackage(PACKAGE)
        try {
            // False where Play services is missing or switched off.
            check(app.bindService(service, connection, Context.BIND_AUTO_CREATE)) { "no Google Play services" }
            return checkNotNull(withTimeoutOrNull(30_000) { answer.await() }) { "no answer from Google Play services" }
        } finally {
            // Also after a refusal, which leaves the connection behind.
            runCatching { app.unbindService(connection) }
        }
    }

    /** The address alone: some versions put the number of the request before it. */
    private fun bare(address: String): String =
        if (address.startsWith("|ID|")) address.substringAfter('|').substringAfter('|').substringAfter('|') else address
}
