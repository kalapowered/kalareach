// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Sends what was tapped in a notification, and puts the outcome into the same notification. It
// never fails quietly.

package to.kala.reach.push

import android.util.Log
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import androidx.core.app.RemoteInput
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import to.kala.reach.R
import to.kala.reach.ReachApp
import to.kala.reach.model.Keys
import uniffi.kr_core.OpenedNote
import uniffi.kr_core.Trouble
import uniffi.kr_core.answerFromPush
import uniffi.kr_core.openNote
import uniffi.kr_wire.Answer
import uniffi.kr_wire.QuestionReply

/** How long connecting and hearing back may take. */
private const val SECONDS = 15u

class AnswerService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private var running = 0

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val tap = intent?.let(Tap::from)
        val typed = intent?.let(RemoteInput::getResultsFromIntent)?.getCharSequence(REPLY)?.toString()?.trim()
        val id = tap?.let { Notifications.id(it.push) } ?: 1
        Notifications.channels(this)
        val sending = Notifications.builder(this)
            .setContentTitle(getString(if (tap?.act == Tap.REMOVE) R.string.removing else R.string.sending_answer))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setProgress(0, 0, true)
            .build()
        startForeground(id, sending, ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE)
        // The notification stays when the service goes.
        stopForeground(STOP_FOREGROUND_DETACH)
        if (tap == null) {
            stopSelf(startId)
            return START_NOT_STICKY
        }
        running++
        scope.launch {
            try {
                send(tap, typed, id)
            } finally {
                withContext(Dispatchers.Main) { if (--running == 0) stopSelf() }
            }
        }
        return START_NOT_STICKY
    }

    private suspend fun send(tap: Tap, typed: String?, id: Int) {
        val keys = Keys(applicationContext)
        var note: OpenedNote? = null
        val outcome: Pair<String, Boolean> = try {
            val opened = openNote(tap.sealed, keys).also { note = it }
            if (tap.act == Tap.REMOVE) {
                val model = withContext(Dispatchers.Main) { (application as ReachApp).model(null) }
                model.core.removePhone(opened.note.machine, tap.value!!)
                getString(R.string.removed) to true
            } else {
                val answer = when (tap.act) {
                    Tap.ALLOW -> Answer.Allow(null)
                    Tap.DENY -> Answer.Deny(null)
                    Tap.CHOICE -> Answer.Replies(listOf(QuestionReply(tap.question!!, listOf(tap.value!!), null)))
                    else -> Answer.Replies(listOf(QuestionReply(tap.question!!, emptyList(), typed.orEmpty())))
                }
                answerFromPush(opened.note, answer, SECONDS, keys)
                getString(
                    when (tap.act) {
                        Tap.ALLOW -> R.string.allowed
                        Tap.DENY -> R.string.denied
                        else -> R.string.sent
                    }) to true
            }
        } catch (e: Trouble.Refused) {
            // Somebody was faster, or the question is gone: the machine says which.
            e.message.removeSuffix(".") to true
        } catch (e: Exception) {
            getString(R.string.didnt_reach, note?.machine ?: getString(R.string.your_computer)) to false
        }
        val (words, final) = outcome
        Log.i("kalareach", "tap ${tap.act}: ${if (final) "answered" else "did not reach"}")
        val result = Notifications.builder(applicationContext)
            .setContentTitle(note?.note?.title ?: getString(R.string.app_name))
            .setContentText(words)
            .setStyle(androidx.core.app.NotificationCompat.BigTextStyle().bigText(words))
            .setOnlyAlertOnce(final)
            .setAutoCancel(true)
        if (final) result.setTimeoutAfter(10_000)
        note?.let {
            result.setContentIntent(Notifications.open(applicationContext, it.note.machine, it.note.session.ifEmpty { null }))
        }
        Notifications.post(applicationContext, id, result.build())
    }

    override fun onTimeout(startId: Int) = stopSelf()

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
