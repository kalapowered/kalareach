// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Sends what was tapped in a notification, and puts the outcome into the same notification. It
// never fails quietly.

package to.kala.reach.push

import android.app.KeyguardManager
import android.app.Notification
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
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
import uniffi.kr_wire.NoteWhat
import uniffi.kr_wire.QuestionReply

/** How long connecting and hearing back may take. */
private const val SECONDS = 15u

/** What became of a tap. Not [final] means that the person should open the app. */
private data class Outcome(val words: String, val final: Boolean, val note: OpenedNote?)

/**
 * It stays in the foreground until every tap has its outcome, so that the system neither blocks its
 * network nor ends it halfway.
 */
class AnswerService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    /** The taps on their way, by notification. Main thread only. */
    private val sending = LinkedHashMap<Int, Pending>()

    private class Pending(val tap: Tap, val notification: Notification, val release: () -> Unit)

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val tap = intent?.let(Tap::from)
        val typed = intent?.let(RemoteInput::getResultsFromIntent)?.getCharSequence(REPLY)?.toString()?.trim()
        val id = tap?.let { Notifications.id(it.push) } ?: 1
        Notifications.channels(this)
        val working = Notifications.builder(this)
            .setContentTitle(getString(if (tap?.act == Tap.REMOVE) R.string.removing else R.string.sending_answer))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setProgress(0, 0, true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .build()
        // Every start has to be answered with a foreground notification; the first one keeps it.
        val first = sending.entries.firstOrNull()
        foreground(first?.key ?: id, first?.value?.notification ?: working)
        if (tap == null || sending.containsKey(id)) {
            if (sending.isEmpty()) stopSelf()
            return START_NOT_STICKY
        }
        if (first != null) Notifications.post(this, id, working)
        val app = application as ReachApp
        // Removing a phone goes over the core's own connections.
        if (tap.act == Tap.REMOVE) runCatching { app.model(null) }
        sending[id] = Pending(tap, working, app.hold())
        scope.launch {
            val outcome = send(tap, typed)
            withContext(Dispatchers.Main) { finish(id, outcome) }
        }
        return START_NOT_STICKY
    }

    private fun foreground(id: Int, notification: Notification) =
        startForeground(id, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE)

    private suspend fun send(tap: Tap, typed: String?): Outcome {
        val keys = Keys(applicationContext)
        var note: OpenedNote? = null
        return try {
            val opened = openNote(tap.sealed, keys).also { note = it }
            // Only Deny counts on a locked phone without our own check: the system asks for the
            // unlock on its buttons, but other apps that press them don't.
            if (!tap.confirmed && tap.act != Tap.DENY && getSystemService(KeyguardManager::class.java).isDeviceLocked) {
                return Outcome(getString(R.string.unlock_to_answer), false, note)
            }
            if (tap.act == Tap.REMOVE) {
                val model = withContext(Dispatchers.Main) { (application as ReachApp).model(null) }
                model.core.removePhone(opened.note.machine, tap.value!!)
                Outcome(getString(R.string.removed), true, note)
            } else {
                val answer = when (tap.act) {
                    Tap.ALLOW -> Answer.Allow(null)
                    Tap.DENY -> Answer.Deny(null)
                    Tap.CHOICE -> Answer.Replies(listOf(QuestionReply(tap.question!!, listOf(tap.value!!), null)))
                    else -> Answer.Replies(listOf(QuestionReply(tap.question!!, emptyList(), typed.orEmpty())))
                }
                answerFromPush(opened.note, answer, SECONDS, keys)
                Outcome(
                    getString(
                        when (tap.act) {
                            Tap.ALLOW -> R.string.allowed
                            Tap.DENY -> R.string.denied
                            else -> R.string.sent
                        }), true, note)
            }
        } catch (e: Trouble.Refused) {
            // Somebody was faster, or the question is gone: the machine says which.
            Outcome(e.text.removeSuffix("."), true, note)
        } catch (e: Exception) {
            didNotReach(note)
        }
    }

    private fun didNotReach(note: OpenedNote?) =
        Outcome(getString(R.string.didnt_reach, note?.machine ?: getString(R.string.your_computer)), false, note)

    private fun finish(id: Int, outcome: Outcome) {
        val done = sending.remove(id) ?: return
        done.release()
        Log.i("kalareach", "tap ${done.tap.act}: ${if (outcome.final) "answered" else "did not reach"}")
        // Before the outcome is posted: the foreground notification goes with the foreground.
        val next = sending.entries.firstOrNull()
        if (next != null) foreground(next.key, next.value.notification) else stopForeground(STOP_FOREGROUND_DETACH)
        post(id, outcome)
        if (next == null) stopSelf()
    }

    private fun post(id: Int, outcome: Outcome) {
        val note = outcome.note
        // A later word from the machine that this ask is over must not take the outcome away.
        if (outcome.final && note != null) {
            when (val what = note.note.what) {
                is NoteWhat.Permission -> Notifications.answeredHere(applicationContext, note.note.machine, what.ask)
                is NoteWhat.Question -> Notifications.answeredHere(applicationContext, note.note.machine, what.ask)
                else -> {}
            }
        }
        val result = Notifications.builder(applicationContext)
            .setContentTitle(note?.note?.title ?: getString(R.string.app_name))
            .setContentText(outcome.words)
            .setStyle(NotificationCompat.BigTextStyle().bigText(outcome.words))
            .setOnlyAlertOnce(outcome.final)
            .setAutoCancel(true)
        if (outcome.final) result.setTimeoutAfter(10_000)
        note?.let {
            result.setContentIntent(Notifications.open(applicationContext, it.note.machine, it.note.session.ifEmpty { null }))
        }
        Notifications.post(applicationContext, id, result.build())
    }

    /** A short service may run a few minutes; what has no outcome by then says so. */
    override fun onTimeout(startId: Int) {
        val keys = Keys(applicationContext)
        for ((id, pending) in sending.toList()) {
            finish(id, didNotReach(runCatching { openNote(pending.tap.sealed, keys) }.getOrNull()))
        }
        stopSelf()
    }

    override fun onDestroy() {
        scope.cancel()
        sending.values.forEach { it.release() }
        sending.clear()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
