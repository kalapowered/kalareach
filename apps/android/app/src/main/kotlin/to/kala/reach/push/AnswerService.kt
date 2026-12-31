// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Sends what was tapped in a notification, and puts the outcome into the same notification. It
// never fails quietly.

package to.kala.reach.push

import android.app.KeyguardManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.RemoteInput
import androidx.core.content.edit
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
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
import uniffi.kr_wire.Why

/** How long connecting and hearing back may take. */
private const val SECONDS = 15u

/** The foreground's own notification. An outcome never goes there: the system would take it along. */
private const val WORKING = 1

/** What became of a tap. [inApp]: the app says it too, on the card of the ask. */
internal data class Outcome(val words: String, val end: End, val inApp: Boolean = false)

internal enum class End {
    /** This answer counts, or somebody else's does. It is said without a sound and goes by itself. */
    SETTLED,

    /**
     * The machine said no. It is said aloud and stays: the word that the ask is over mostly comes
     * along with the refusal, and says nothing about the agent that may still wait.
     */
    REFUSED,

    /** The machine didn't say. It is said aloud and stays until the ask is over. */
    UNKNOWN,
}

/** Only when somebody was faster is there nothing left to do. */
internal fun refused(e: Trouble.Refused) = when (e.why) {
    Why.ALREADY_ANSWERED -> Outcome(e.text.removeSuffix("."), End.SETTLED)
    else -> Outcome(e.text, End.REFUSED)
}

/**
 * It stays in the foreground until every tap has its outcome, so that the system neither blocks its
 * network nor ends it halfway.
 */
class AnswerService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    /** The taps on their way, by notification. Main thread only. */
    private val sending = LinkedHashMap<String, Pending>()
    private var latest = 0

    private class Pending(val tap: Tap, val note: OpenedNote?, val release: () -> Unit)

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        latest = startId
        val tap = intent?.let(Tap::from)
        val typed = intent?.let(RemoteInput::getResultsFromIntent)?.getCharSequence(REPLY)?.toString()?.trim()
        Notifications.channels(this)
        val title = getString(if (tap?.act == Tap.REMOVE) R.string.removing else R.string.sending_answer)
        // Every start has to be answered with a foreground notification. The system holds this one
        // back for the few seconds that sending takes; the ask's own notification says "Sending".
        startForeground(
            WORKING,
            working(title).setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_DEFERRED).build(),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE,
        )
        if (tap == null || tap.push in sending) {
            rest()
            return START_NOT_STICKY
        }
        if (tap.act == Tap.TEXT && typed.isNullOrBlank()) {
            Notifications.again(this, tap, R.string.type_answer, ownPrompt = false)
            rest()
            return START_NOT_STICKY
        }
        val app = application as ReachApp
        if (tap.act == Tap.REMOVE) {
            Notifications.post(this, Notifications.id(tap.push), working(title).build())
        } else if (saidInApp(tap)) {
            Notifications.hide(this, tap.push)
        } else {
            Notifications.post(this, Notifications.id(tap.push), working(title).addExtras(Notifications.onCard).build())
        }
        // What a tap sends goes over the core, up before anything is sent. A connection of its own
        // beside the core of an app that opens meanwhile would push that one off the relay.
        runCatching { app.model(null) }
        val note = runCatching { openNote(tap.sealed, Keys(this)) }.getOrNull()
        Unanswered.add(this, tap.push, note?.note?.title)
        sending[tap.push] = Pending(tap, note, app.hold())
        scope.launch {
            // The system asks for the unlock on these buttons; only a phone that didn't is asked
            // by us. Deny counts on a locked phone.
            val outcome = if (!tap.confirmed && tap.act != Tap.DENY && stillLocked()) null else send(tap, note, typed)
            withContext(Dispatchers.Main) { finish(tap.push, outcome) }
        }
        return START_NOT_STICKY
    }

    /**
     * The app is up, and the card of the ask can say it all. Android keeps the field of a typed reply
     * until its notification has changed, so such a one isn't taken away.
     */
    private fun saidInApp(tap: Tap) = (application as ReachApp).shown && tap.act != Tap.TEXT

    private fun working(title: String) = Notifications.builder(this)
        .setContentTitle(title)
        .setOnlyAlertOnce(true)
        .setSilent(true)
        .setProgress(0, 0, true)

    /** The system's own unlock can take a moment to be known here. */
    private suspend fun stillLocked(): Boolean {
        val guard = getSystemService(KeyguardManager::class.java)
        repeat(15) {
            if (!guard.isDeviceLocked) return false
            delay(100)
        }
        return guard.isDeviceLocked
    }

    private suspend fun send(tap: Tap, note: OpenedNote?, typed: String?): Outcome {
        val opened = note ?: return didNotReach(null)
        var inApp = false
        return try {
            val app = application as ReachApp
            if (tap.act == Tap.REMOVE) {
                val model = withContext(Dispatchers.Main) { app.model(null) }
                model.core.removePhone(opened.note.machine, tap.value!!)
                Outcome(getString(R.string.removed), End.SETTLED)
            } else {
                val answer = when (tap.act) {
                    Tap.ALLOW -> Answer.Allow(null)
                    Tap.DENY -> Answer.Deny(null)
                    Tap.CHOICE -> Answer.Replies(listOf(QuestionReply(tap.question!!, listOf(tap.value!!), null)))
                    else -> Answer.Replies(listOf(QuestionReply(tap.question!!, emptyList(), typed)))
                }
                val ask = Notifications.askOf(opened.note)
                val model = withContext(Dispatchers.Main) {
                    runCatching { app.model(null) }.getOrNull()?.also { if (ask != null) it.noteSends(ask, answer) }
                }
                var arrived = false
                try {
                    answerFromPush(opened.note, answer, SECONDS, Keys(applicationContext))
                    arrived = true
                } finally {
                    withContext(NonCancellable + Dispatchers.Main) { if (ask != null) inApp = model?.noteSent(ask, arrived) == true }
                }
                Outcome(
                    getString(
                        when (tap.act) {
                            Tap.ALLOW -> R.string.allowed
                            Tap.DENY -> R.string.denied
                            else -> R.string.sent
                        }), End.SETTLED, inApp)
            }
        } catch (e: Trouble.Refused) {
            refused(e).copy(inApp = inApp)
        } catch (e: Trouble.NotPaired) {
            Outcome(e.text, End.REFUSED)
        } catch (e: Trouble.NoAnswer) {
            unconfirmed(opened)
        } catch (e: Exception) {
            didNotReach(opened)
        }
    }

    private fun didNotReach(note: OpenedNote?) =
        Outcome(getString(R.string.didnt_reach, note?.machine ?: getString(R.string.your_computer)), End.UNKNOWN)

    /** It may have arrived: the machine just didn't say. */
    private fun unconfirmed(note: OpenedNote?) =
        Outcome(getString(R.string.answer_unconfirmed, note?.machine ?: getString(R.string.your_computer)), End.UNKNOWN)

    private fun finish(push: String, outcome: Outcome?) {
        val done = sending.remove(push) ?: return
        done.release()
        Log.i("kalareach", "tap ${done.tap.act}: " + when {
            outcome == null -> "still locked"
            outcome.end == End.SETTLED -> "answered"
            else -> "not answered"
        })
        if (outcome == null) {
            Notifications.again(this, done.tap, R.string.unlock_to_answer, ownPrompt = true)
        } else {
            Notifications.outcome(this, push, done.note, outcome, inFront = saidInApp(done.tap))
        }
        Unanswered.remove(this, push)
        rest()
    }

    /** Leaves the foreground when nothing is on its way, unless another start is already queued. */
    private fun rest() {
        if (sending.isNotEmpty()) return
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelfResult(latest)
    }

    /** A short service may run a few minutes; what has no outcome by then says so. */
    override fun onTimeout(startId: Int) {
        for ((push, pending) in sending.toList()) finish(push, unconfirmed(pending.note))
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

/**
 * The taps that have no outcome yet, written down so that one is not lost when the app ends while
 * sending it. Nothing is sent again by itself.
 */
object Unanswered {
    private fun file(context: Context) = context.getSharedPreferences("sending", Context.MODE_PRIVATE)

    fun add(context: Context, push: String, title: String?) =
        file(context).edit(commit = true) { putString(push, title ?: "") }

    fun remove(context: Context, push: String) = file(context).edit { remove(push) }

    /** At the start of the process: what is still written down never got its outcome. */
    fun report(context: Context) {
        val left = file(context).all
        if (left.isEmpty()) return
        Notifications.channels(context)
        val words = context.getString(R.string.answer_unconfirmed_closed)
        for ((push, title) in left) {
            Notifications.post(
                context,
                Notifications.id(push),
                Notifications.builder(context)
                    .setContentTitle((title as? String)?.ifEmpty { null } ?: context.getString(R.string.app_name))
                    .setContentText(words)
                    .setStyle(NotificationCompat.BigTextStyle().bigText(words))
                    .setContentIntent(Notifications.open(context, null, null))
                    .setAutoCancel(true)
                    .build(),
            )
        }
        file(context).edit { clear() }
    }
}
