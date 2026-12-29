// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What a push looks like. One notification for each thing a machine tells about; a newer one takes
// its place, and buttons exist only when the note could be opened.

package to.kala.reach.push

import android.util.Log
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.widget.RemoteViews
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput
import androidx.core.content.edit
import to.kala.reach.MainActivity
import to.kala.reach.R
import to.kala.reach.model.Keys
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_core.OpenedNote
import uniffi.kr_core.openNote
import uniffi.kr_wire.NoteWhat

private const val NEEDS = "needs"
private const val DONE = "done"
const val REPLY = "reply"

object Notifications {
    fun channels(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(NEEDS, context.getString(R.string.channel_needs), NotificationManager.IMPORTANCE_HIGH).apply {
                lockscreenVisibility = Notification.VISIBILITY_PRIVATE
            })
        manager.createNotificationChannel(
            NotificationChannel(DONE, context.getString(R.string.channel_done), NotificationManager.IMPORTANCE_DEFAULT).apply {
                lockscreenVisibility = Notification.VISIBILITY_PRIVATE
            })
    }

    private fun memory(context: Context) = context.getSharedPreferences("push", Context.MODE_PRIVATE)

    fun id(push: String) = push.hashCode()

    /** A push has arrived: [sealed] is the note, [push] names the notification it belongs to. */
    fun show(context: Context, sealed: String, push: String, loud: Boolean) {
        channels(context)
        val opened = runCatching { openNote(sealed, Keys(context)) }.getOrNull()
        if (opened == null) {
            // Nothing is known about it, so nothing more is said, and it has no buttons.
            if (loud) post(context, id(push), plain(context).build())
            return
        }
        shows(context, opened, sealed, push, loud)
    }

    /** The note has been opened; [sealed] goes on with its buttons, to be opened again when one is used. */
    fun shows(context: Context, opened: OpenedNote, sealed: String, push: String, loud: Boolean) {
        channels(context)
        val note = opened.note
        val memory = memory(context)
        // Pushes can arrive out of order; an older one never replaces or removes a newer one.
        val at = note.at.toLong()
        if (at < memory.getLong("at.$push", 0)) return
        memory.edit { putLong("at.$push", at) }
        prune(context)
        val prefs = Prefs(context)
        when (val what = note.what) {
            is NoteWhat.Over -> {
                val ask = OpenAsk.key(note.machine, what.ask)
                done(context, ask)
                if (memory.getString("ask.$push", null) == ask) cancel(context, push)
                return
            }
            is NoteWhat.Finished -> if (!prefs.notifyFinished) return
            is NoteWhat.Paired -> {}
            else -> if (!prefs.notifyNeeds) return
        }
        val ask = when (val what = note.what) {
            is NoteWhat.Permission -> what.ask
            is NoteWhat.Question -> what.ask
            is NoteWhat.NeedsYou -> what.ask
            else -> null
        }?.let { OpenAsk.key(note.machine, it) }
        // Over already, even if the word that it is came first.
        if (ask != null && memory.contains("done.$ask")) return
        memory.edit {
            putString("ask.$push", ask)
            if (ask != null) putString("of.$ask", push)
            if (note.session.isNotEmpty()) {
                val key = "session.${note.machine}/${note.session}"
                putStringSet(key, memory.getStringSet(key, emptySet())!! + push)
            }
        }
        post(context, id(push), build(context, opened, sealed, push, loud, prefs).build())
        Log.i("kalareach", "notification shown")
    }

    /** The person is looking at this session now. */
    fun seen(context: Context, ref: SessionRef) {
        val memory = memory(context)
        val key = "session.${ref.machine}/${ref.session}"
        memory.getStringSet(key, emptySet())!!.forEach { cancel(context, it) }
        memory.edit { remove(key) }
    }

    /** An ask is over, answered in the app or elsewhere: its notification goes. */
    fun answered(context: Context, machine: String, id: String) {
        val ask = OpenAsk.key(machine, id)
        val memory = memory(context)
        done(context, ask)
        val push = memory.getString("of.$ask", null) ?: return
        if (memory.getString("ask.$push", null) == ask) cancel(context, push)
    }

    /** An ask was answered from its notification, which now shows the outcome and stays. */
    fun answeredHere(context: Context, machine: String, id: String) {
        val ask = OpenAsk.key(machine, id)
        val memory = memory(context)
        done(context, ask)
        val push = memory.getString("of.$ask", null) ?: return
        if (memory.getString("ask.$push", null) == ask) memory.edit { remove("ask.$push") }
    }

    private fun done(context: Context, ask: String) =
        memory(context).edit { putLong("done.$ask", System.currentTimeMillis()) }

    /** Forgets what is a week old, so that the file stays small. */
    private fun prune(context: Context) {
        val memory = memory(context)
        val all = memory.all
        if (all.size < 300) return
        val old = System.currentTimeMillis() - 7 * 24 * 3_600_000L
        val gone = all.filter { (_, value) -> value is Long && value < old }.keys
        memory.edit {
            for (key in gone) {
                val id = key.substringAfter('.')
                remove(key)
                remove(if (key.startsWith("at.")) "ask.$id" else "of.$id")
            }
            for ((key, value) in all) {
                if (key.startsWith("session.") && value is Set<*>) {
                    val kept = value.filterIsInstance<String>().filter { "at.$it" !in gone }.toSet()
                    if (kept.isEmpty()) remove(key) else putStringSet(key, kept)
                }
            }
        }
    }

    private fun cancel(context: Context, push: String) {
        memory(context).edit { remove("ask.$push") }
        NotificationManagerCompat.from(context).cancel(id(push))
    }

    @Suppress("MissingPermission")
    fun post(context: Context, id: Int, notification: Notification) {
        val manager = NotificationManagerCompat.from(context)
        if (manager.areNotificationsEnabled()) manager.notify(id, notification)
    }

    fun builder(context: Context, channel: String = NEEDS) = NotificationCompat.Builder(context, channel)
        .setSmallIcon(R.drawable.ic_stat_mark)
        .setColor(context.getColor(R.color.notification))

    private fun plain(context: Context) = builder(context)
        .setContentTitle(context.getString(R.string.app_name))
        .setContentText(context.getString(R.string.something_needs_you))
        .setContentIntent(open(context, null, null))
        .setAutoCancel(true)

    fun open(context: Context, machine: String?, session: String?): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
            .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            .setData(Uri.Builder().scheme("kr").authority("open").appendPath(machine.orEmpty()).appendPath(session.orEmpty()).build())
        if (machine != null) intent.putExtra(MainActivity.OPEN_MACHINE, machine)
        if (session != null) intent.putExtra(MainActivity.OPEN_SESSION, session)
        return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    private fun build(
        context: Context,
        opened: OpenedNote,
        sealed: String,
        push: String,
        loud: Boolean,
        prefs: Prefs,
    ): NotificationCompat.Builder {
        val note = opened.note
        val what = note.what
        val channel = if (what is NoteWhat.Finished) DONE else NEEDS
        val b = builder(context, channel)
            .setContentTitle(note.title)
            .setContentText(note.body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(note.body))
            .setWhen(note.at.toLong())
            .setShowWhen(true)
            .setCategory(if (what is NoteWhat.Finished) NotificationCompat.CATEGORY_STATUS else NotificationCompat.CATEGORY_MESSAGE)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            // What a locked phone shows when the person hides what notifications say.
            .setPublicVersion(
                builder(context, channel)
                    .setContentTitle(context.getString(R.string.app_name))
                    .setContentText(context.getString(R.string.something_needs_you))
                    .build())
            .setSilent(!loud)
        val session = note.session.ifEmpty { null }
        b.setContentIntent(open(context, note.machine, session))
        if (what is NoteWhat.Finished) b.setAutoCancel(true)

        fun tap(act: String, value: String? = null, question: String? = null) =
            Tap(sealed, push, act, value, question)

        /** A button that only an unlocked phone may press, and by default only after a fingerprint. */
        fun guarded(label: String, tap: Tap): NotificationCompat.Action {
            val intent = if (prefs.unlockBeforeAllow) confirm(context, tap, note.body) else tap.service(context)
            return NotificationCompat.Action.Builder(0, label, intent)
                .setAuthenticationRequired(!prefs.unlockBeforeAllow)
                .build()
        }

        fun openButton() {
            b.addAction(NotificationCompat.Action.Builder(0, context.getString(R.string.open), open(context, note.machine, session)).build())
        }

        when (what) {
            is NoteWhat.Permission -> {
                b.addAction(
                    NotificationCompat.Action.Builder(0, context.getString(R.string.deny), tap(Tap.DENY).service(context)).build())
                b.addAction(guarded(context.getString(R.string.allow), tap(Tap.ALLOW)))
            }
            is NoteWhat.Question -> {
                val choices = what.choices
                if (choices.size > 4) {
                    openButton()
                } else {
                    // Three buttons are all a notification has; more choices get a row of their own.
                    val spare = if (what.free) 2 else 3
                    if (choices.size <= spare) {
                        for (choice in choices) b.addAction(guarded(choice.name, tap(Tap.CHOICE, choice.id, what.question)))
                    } else {
                        val view = RemoteViews(context.packageName, R.layout.notification_choices)
                        view.setTextViewText(R.id.title, note.title)
                        view.setTextViewText(R.id.body, note.body)
                        listOf(R.id.c0, R.id.c1, R.id.c2, R.id.c3).forEachIndexed { i, slot ->
                            val choice = choices.getOrNull(i)
                            view.setViewVisibility(slot, if (choice == null) android.view.View.GONE else android.view.View.VISIBLE)
                            if (choice != null) {
                                view.setTextViewText(slot, choice.name)
                                view.setOnClickPendingIntent(slot, confirm(context, tap(Tap.CHOICE, choice.id, what.question), note.body))
                            }
                        }
                        b.setStyle(NotificationCompat.DecoratedCustomViewStyle()).setCustomBigContentView(view)
                    }
                    if (what.free) {
                        val input = RemoteInput.Builder(REPLY).setLabel(context.getString(R.string.type_answer)).build()
                        b.addAction(
                            NotificationCompat.Action.Builder(
                                0, context.getString(R.string.reply),
                                tap(Tap.TEXT, question = what.question).service(context, mutable = true))
                                .addRemoteInput(input)
                                .setAllowGeneratedReplies(false)
                                .setAuthenticationRequired(true)
                                .build())
                    }
                }
            }
            is NoteWhat.NeedsYou -> openButton()
            is NoteWhat.Paired -> b.addAction(
                NotificationCompat.Action.Builder(0, context.getString(R.string.remove), tap(Tap.REMOVE, what.phone).service(context))
                    .setAuthenticationRequired(true)
                    .build())
            is NoteWhat.Finished, is NoteWhat.Over, NoteWhat.Unknown -> {}
        }
        return b
    }

    private fun confirm(context: Context, tap: Tap, what: String): PendingIntent = PendingIntent.getActivity(
        context,
        0,
        tap.into(Intent(context, ConfirmActivity::class.java)).putExtra(ConfirmActivity.WHAT, what),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
}
