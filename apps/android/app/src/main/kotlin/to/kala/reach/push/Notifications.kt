// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What a push looks like. One notification for each thing a machine tells about; a newer one takes
// its place, and buttons exist only when the note could be opened.

package to.kala.reach.push

import android.graphics.Typeface
import android.text.SpannableString
import android.text.style.RelativeSizeSpan
import android.text.style.StyleSpan
import android.util.Log
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.util.Base64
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
import java.security.MessageDigest
import uniffi.kr_core.OpenedNote
import uniffi.kr_core.Unconfirmed
import uniffi.kr_core.openNote
import uniffi.kr_wire.Note
import uniffi.kr_wire.NoteChoice
import uniffi.kr_wire.NoteWhat

private const val NEEDS = "needs"
private const val DONE = "done"
const val REPLY = "reply"

object Notifications {
    /** Numbers are being compared, so no notification comes up over them. */
    @Volatile
    var quiet = false

    /**
     * The machines whose questions the app is showing by itself as they come: one of theirs makes no
     * sound and no banner of its own over it.
     */
    @Volatile
    var inApp: Set<String> = emptySet()

    /** The session that somebody looks at, while its computer is there: what is done in it shows there. */
    @Volatile
    var looked: SessionRef? = null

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

    private const val DAY = 24 * 3_600_000L
    /** The tag of the summary that a waiting notification has, under the same number as itself. */
    private const val SUMMARY = "summary"
    private const val UNSENT = "unsent"
    private const val ON_CARD = "card"

    /** What the ask's own card in the app says as well: it goes when the app comes to the front. */
    val onCard get() = Bundle().apply { putBoolean(ON_CARD, true) }
    /** The start of a waiting notification's group. NotificationCompat puts silent ones in its own. */
    private const val WAITING = "waiting."

    // What a notification is sure to show of its text, by itself and above its own rows of choices.
    private const val TEXT_LINES = 8
    private const val SHADE = 412
    private const val ROW_LINES = 2

    /** How long a phone remembers a note, and the oldest that one from a `kr` without a send time may be. */
    private const val OLDEST = 31 * DAY

    /**
     * Older than Google keeps it for a phone that is off (a day, a week for one about pairing), with a
     * day for clocks that differ. A `kr` that doesn't say when it sent keeps trying for a month.
     */
    private fun old(note: Note, now: Long): Boolean {
        val sent = note.sent.toLong()
        if (sent <= 0) return now - note.at.toLong() > OLDEST
        return now - sent > kept(note)
    }

    private fun kept(note: Note) = DAY * when (note.what) {
        is NoteWhat.Paired, NoteWhat.CodeUsed, is NoteWhat.Removed -> 8
        else -> 2
    }

    /**
     * A `kr` stamps a note anew at each try. One that was already too old when Google took it, at
     * [handed], comes from a computer whose clock is behind: what it sends can't be told from a
     * push that is sent again, and would vanish here without a word.
     */
    internal fun stampedBehind(sent: Long, handed: Long, kept: Long) = sent > 0 && handed - sent > kept

    /** The name a note is remembered by, whatever way its bytes are written down. */
    private fun once(sealed: String): String {
        val bytes = runCatching { Base64.decode(sealed.trim(), Base64.DEFAULT) }.getOrElse { sealed.toByteArray() }
        return "seen." + Base64.encodeToString(MessageDigest.getInstance("SHA-256").digest(bytes), Base64.NO_WRAP)
    }

    /** A push has arrived: [sealed] is the note, [push] names the notification it belongs to. */
    fun show(context: Context, sealed: String, push: String, loud: Boolean, handed: Long) {
        channels(context)
        val opened = runCatching { openNote(sealed, Keys(context)) }.getOrNull()
        if (opened == null) {
            // Nothing is known about it, so nothing more is said, and it has no buttons.
            if (loud) post(context, id(push), plain(context).setSilent(quiet).build())
            return
        }
        shows(context, opened, sealed, push, loud, handed)
    }

    /** The note has been opened; [sealed] goes on with its buttons, to be opened again when one is used. */
    @Synchronized
    fun shows(context: Context, opened: OpenedNote, sealed: String, push: String, loud: Boolean, handed: Long) {
        channels(context)
        val note = opened.note
        val memory = memory(context)
        // Pushes can arrive out of order; an older one never replaces or removes a newer one.
        val at = note.at.toLong()
        if (at < memory.getLong("at.$push", 0)) return
        // Whoever keeps an old push can send it again: it is too old, or it has been here before
        // and its notification is gone.
        val now = System.currentTimeMillis()
        if (old(note, now)) {
            if (loud && stampedBehind(note.sent.toLong(), handed, kept(note))) wrongClock(context, note.machine, opened.machine)
            return
        }
        val once = once(sealed)
        // Google hands a push over twice now and then: while the first one shows, it stays, quietly.
        val again = memory.contains(once)
        if (again && !shown(context, push)) return
        memory.edit {
            putLong("at.$push", at)
            putLong(once, now)
        }
        keep(context, note)
        prune(context)
        val prefs = Prefs(context)
        when (val what = note.what) {
            is NoteWhat.Over -> {
                val ask = OpenAsk.key(note.machine, what.ask)
                done(context, ask)
                // A turn that ended is no ask, and is taken away by its name alone.
                if (memory.getString("ask.$push", null) == ask || memory.contains("turn.$push")) cancel(context, push)
                return
            }
            is NoteWhat.Finished -> if (!prefs.notifyFinished || SessionRef(note.machine, note.session) == looked) return
            is NoteWhat.Paired, NoteWhat.CodeUsed, is NoteWhat.Removed -> {}
            else -> if (!prefs.notifyNeeds) return
        }
        val ask = askOf(note)
        // Over already, even if the word that it is came first.
        if (ask != null && memory.contains("done.$ask")) return
        memory.edit {
            putString("ask.$push", ask)
            if (note.what is NoteWhat.Finished) putBoolean("turn.$push", true)
            if (ask != null) putString("of.$ask", push)
            if (note.session.isNotEmpty()) {
                val key = "session.${note.machine}/${note.session}"
                putStringSet(key, memory.getStringSet(key, emptySet())!! + push)
            }
        }
        val banner = loud && !again && !quiet && !(ask != null && note.machine in inApp)
        post(context, id(push), build(context, opened, sealed, push, banner).build())
        Log.i("kalareach", "notification shown")
    }

    /**
     * A push says what still waits on its machine. The quiet push that takes a notification away can
     * go missing, so what was asked before this one and isn't listed goes now.
     */
    private fun keep(context: Context, note: Note) {
        val open = note.open ?: return
        val memory = memory(context)
        val waiting = open.map { OpenAsk.key(note.machine, it) }.toSet() + listOfNotNull(askOf(note))
        val mine = OpenAsk.key(note.machine, "")
        for ((key, value) in memory.all) {
            if (!key.startsWith("ask.") || value !is String || !value.startsWith(mine) || value in waiting) continue
            val push = key.removePrefix("ask.")
            // One that doesn't say when it was asked may be newer than this word: it stays.
            if (memory.getLong("at.$push", Long.MAX_VALUE) >= note.sent.toLong()) continue
            done(context, value)
            cancel(context, push)
        }
    }

    /**
     * Something happened on the account. [kind] is "machine" (a computer joined), "phone" (a new phone
     * did, and [name] is its name) or "nobody" (everybody was signed out).
     */
    fun joined(context: Context, kind: String, push: String) {
        channels(context)
        val intent = Door.intent(context)
            .setData(Uri.Builder().scheme("kr").authority("account").appendPath(kind).build())
            .putExtra(MainActivity.OPEN_ACCOUNT, true)
            .putExtra(MainActivity.OPEN_NEW_PHONE, kind == "phone")
        val open = PendingIntent.getActivity(
            context, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val notification = builder(context)
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(
                when {
                    kind == "machine" -> context.getString(R.string.computer_joined)
                    kind == "nobody" -> context.getString(R.string.signed_everybody_out)
                    else -> context.getString(R.string.phone_joined)
                },
            )
            .setContentIntent(open)
            .setAutoCancel(true)
            // Google hands a push over twice now and then.
            .setOnlyAlertOnce(true)
            .setSilent(quiet)
            .build()
        post(context, id(push), notification)
    }

    /** The ask a note is about, as it is kept: under its machine and its id. */
    internal fun askOf(note: Note): String? = when (val what = note.what) {
        is NoteWhat.Permission -> what.ask
        is NoteWhat.Question -> what.ask
        is NoteWhat.NeedsYou -> what.ask
        else -> null
    }?.let { OpenAsk.key(note.machine, it) }

    /** Puts the ask back with its buttons after a tap that could not count, saying why. */
    @Synchronized
    fun again(context: Context, tap: Tap, why: Int, ownPrompt: Boolean) {
        val opened = runCatching { openNote(tap.sealed, Keys(context)) }.getOrNull() ?: return
        val ask = askOf(opened.note)
        if (ask != null && memory(context).contains("done.$ask")) return cancel(context, tap.push)
        val built = build(context, opened, tap.sealed, tap.push, loud = true, ownPrompt)
        post(context, id(tap.push), built.setSubText(context.getString(why)).build())
    }

    private fun shown(context: Context, push: String) =
        context.getSystemService(NotificationManager::class.java).activeNotifications
            .any { it.id == id(push) && it.tag == null }

    /**
     * The person is looking at this session now, with the ask [asked] on screen: that ask's
     * notification is seen, and those that ask nothing. Another ask of the session keeps its own.
     */
    @Synchronized
    fun seen(context: Context, ref: SessionRef, asked: String?) {
        val memory = memory(context)
        val key = "session.${ref.machine}/${ref.session}"
        val (gone, kept) = memory.getStringSet(key, emptySet())!!.partition {
            val ask = memory.getString("ask.$it", null)
            ask == null || ask == asked
        }
        gone.forEach { cancel(context, it) }
        memory.edit { if (kept.isEmpty()) remove(key) else putStringSet(key, kept.toSet()) }
    }

    /**
     * An answer given in the app didn't get through, and the app is away. It is said beside the ask's
     * own notification, which keeps its buttons, and goes once the ask is over or the session is
     * looked at.
     */
    @Synchronized
    fun notThrough(context: Context, ask: OpenAsk, title: String, words: String) {
        val memory = memory(context)
        // Over meanwhile, answered here or elsewhere: nothing is lost that anybody waits for.
        if (memory.contains("done.${ask.id}")) return
        channels(context)
        val push = "lost.${ask.id}"
        val session = "session.${ask.machine.id}/${ask.ask.session}"
        memory.edit {
            // With the time, it is forgotten with the other notes.
            putLong("at.$push", System.currentTimeMillis())
            putStringSet(session, memory.getStringSet(session, emptySet())!! + push)
        }
        post(context, id(push), lost(context, title, words, open(context, ask.machine.id, ask.ask.session.ifEmpty { null }, ask.id)))
    }

    private fun wrongClock(context: Context, machine: String, name: String) {
        val words = context.getString(R.string.clock_words)
        val tap = open(context, machine, null)
        // Under the computer's own name, so that each further note from it replaces this one quietly.
        post(context, id("clock.$machine"), lost(context, context.getString(R.string.clock_title, name), words, tap))
    }

    /** Whether the phone has said already that this message hasn't got through. */
    fun told(context: Context, message: String) = memory(context).contains("at.msg.$message")

    /** A message that no computer has confirmed, when the app is away. */
    @Synchronized
    @SuppressLint("MissingPermission")
    fun notSent(context: Context, message: Unconfirmed, title: String, words: String) {
        channels(context)
        val manager = NotificationManagerCompat.from(context)
        if (!manager.areNotificationsEnabled()) return
        // Once is enough: nobody has to hear it again each time the app is left.
        memory(context).edit { putLong("at.msg.${message.id}", System.currentTimeMillis()) }
        val tap = open(context, message.machine, message.session.ifEmpty { null })
        manager.notify(UNSENT, id(message.id), lost(context, title, words, tap))
    }

    /** The app is in front: it says itself what became of each message, and of an answer that counts. */
    fun opened(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        for (shown in manager.activeNotifications) {
            if (shown.tag == UNSENT || shown.notification.extras.getBoolean(ON_CARD)) manager.cancel(shown.tag, shown.id)
        }
    }

    private fun lost(context: Context, title: String, words: String, tap: PendingIntent) = builder(context)
        .setContentTitle(title)
        .setContentText(words)
        .setStyle(NotificationCompat.BigTextStyle().bigText(words))
        .setContentIntent(tap)
        .setAutoCancel(true)
        // Said again by a second wait that ran beside the first, it doesn't ring again.
        .setOnlyAlertOnce(true)
        .build()

    /** The computer is off this phone: what was posted about it goes with it. */
    @Synchronized
    fun removed(context: Context, machine: String) {
        val memory = memory(context)
        val pushes = mutableSetOf("clock.$machine")
        for ((key, value) in memory.all) {
            if (key.startsWith("ask.") && value is String && value.startsWith(OpenAsk.key(machine, ""))) {
                pushes += key.removePrefix("ask.")
            }
            if (key.startsWith("session.$machine/") && value is Set<*>) {
                pushes += value.filterIsInstance<String>()
                memory.edit { remove(key) }
            }
        }
        for (push in pushes) cancel(context, push)
    }

    /** An ask is over, answered in the app or elsewhere: its notification goes. */
    @Synchronized
    fun answered(context: Context, machine: String, id: String) {
        val ask = OpenAsk.key(machine, id)
        val memory = memory(context)
        done(context, ask)
        val push = memory.getString("of.$ask", null) ?: return
        if (memory.getString("ask.$push", null) == ask) cancel(context, push)
    }

    /**
     * An answer goes out while the app is in front, whose card shows that. Android makes a banner over
     * the app of anything that takes the place of a notification from the lock screen, silent or not.
     */
    fun hide(context: Context, push: String) {
        NotificationManagerCompat.from(context).cancel(id(push))
        NotificationManagerCompat.from(context).cancel(SUMMARY, id(push))
    }

    /** What became of a tap, in place of the ask it was about; nothing where the app, [inFront], says it itself. */
    @Synchronized
    internal fun outcome(context: Context, push: String, opened: OpenedNote?, outcome: Outcome, inFront: Boolean) {
        val note = opened?.note
        val settled = outcome.end == End.SETTLED
        val ask = note?.let(::askOf)
        if (ask != null) {
            // Not one that was refused: the machine can show something new under the same number.
            if (settled) done(context, ask)
            // The word from the machine that this ask is over must not take the outcome away.
            if (outcome.end != End.UNKNOWN) memory(context).edit { remove("ask.$push") }
        }
        if (settled && inFront && outcome.inApp) return hide(context, push)
        val result = builder(context)
            .setContentTitle(note?.title ?: context.getString(R.string.app_name))
            .setContentText(outcome.words)
            .setStyle(NotificationCompat.BigTextStyle().bigText(outcome.words))
            .setSubText(note?.folder?.ifEmpty { null })
            .setSilent(settled)
            .setAutoCancel(true)
        if (settled) result.setTimeoutAfter(10_000)
        if (settled && outcome.inApp) result.addExtras(onCard)
        if (note != null) result.setContentIntent(open(context, note.machine, note.session.ifEmpty { null }))
        post(context, id(push), result.build())
    }

    private fun done(context: Context, ask: String) {
        memory(context).edit { putLong("done.$ask", System.currentTimeMillis()) }
        // What was said about an answer that didn't get through is over with the ask.
        cancel(context, "lost.$ask")
    }

    /** Forgets what no push can bring back any more, so that the file stays small. */
    private fun prune(context: Context) {
        val memory = memory(context)
        val all = memory.all
        if (all.size < 300) return
        // A day longer than a note is shown, so that none is forgotten while it could still come.
        val old = System.currentTimeMillis() - OLDEST - DAY
        val gone = all.filter { (_, value) -> value is Long && value < old }.keys
        memory.edit {
            for (key in gone) {
                val id = key.substringAfter('.')
                remove(key)
                remove(if (key.startsWith("at.")) "ask.$id" else "of.$id")
                if (key.startsWith("at.")) remove("turn.$id")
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
        memory(context).edit {
            remove("ask.$push")
            remove("turn.$push")
        }
        hide(context, push)
    }

    @Suppress("MissingPermission")
    fun post(context: Context, id: Int, notification: Notification) {
        val manager = NotificationManagerCompat.from(context)
        if (!manager.areNotificationsEnabled()) return
        manager.notify(id, notification)
        // A group of its own needs a summary, or the system puts it into a group with others all the
        // same. The system shows no summary of a single notification.
        val group = notification.group?.takeIf { it.startsWith(WAITING) } ?: return manager.cancel(SUMMARY, id)
        manager.notify(
            SUMMARY, id,
            builder(context).setGroup(group).setGroupSummary(true)
                .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
                .build(),
        )
    }

    fun builder(context: Context, channel: String = NEEDS) = NotificationCompat.Builder(context, channel)
        .setSmallIcon(R.drawable.ic_stat_mark)
        .setColor(context.getColor(R.color.notification))
        // The system makes buttons of its own from addresses and links it finds in the words, and
        // what a command mentions is nothing to tap.
        .setAllowSystemGeneratedContextualActions(false)
        // Android 16, as it first came out, mutes a new one that belongs to no group while another one
        // of ours shows. In a group without a summary it rings, and is put with the others after that.
        .apply { if (Build.VERSION.SDK_INT == Build.VERSION_CODES.BAKLAVA) setGroup("ours") }

    private fun plain(context: Context) = builder(context)
        .setContentTitle(context.getString(R.string.app_name))
        .setContentText(context.getString(R.string.something_needs_you))
        .setContentIntent(open(context, null, null))
        .setAutoCancel(true)

    fun open(context: Context, machine: String?, session: String?, ask: String? = null): PendingIntent {
        val intent = Door.intent(context)
            .setData(
                Uri.Builder().scheme("kr").authority("open")
                    .appendPath(machine.orEmpty()).appendPath(session.orEmpty()).appendPath(ask.orEmpty()).build())
        if (machine != null) intent.putExtra(MainActivity.OPEN_MACHINE, machine)
        if (session != null) intent.putExtra(MainActivity.OPEN_SESSION, session)
        if (ask != null) intent.putExtra(MainActivity.OPEN_ASK, ask)
        return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    private fun build(
        context: Context,
        opened: OpenedNote,
        sealed: String,
        push: String,
        loud: Boolean,
        ownPrompt: Boolean = false,
    ): NotificationCompat.Builder {
        val note = opened.note
        val what = note.what
        val channel = if (what is NoteWhat.Finished) DONE else NEEDS
        val b = builder(context, channel)
            .setContentTitle(note.title)
            .setContentText(note.body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(note.body))
            // Tells two sessions of one agent apart.
            .setSubText(note.folder.ifEmpty { null })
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
        // What waits for an answer stands by itself: in a group with older ones, its buttons are a
        // second tap away on a locked phone.
        if (what !is NoteWhat.Finished || note.asks) b.setGroup(WAITING + push)
        val screen = context.resources.configuration
        // The shade is a narrow panel also on a wide screen.
        val fit = NoteFit(minOf(screen.smallestScreenWidthDp, SHADE), screen.fontScale)
        val session = note.session.ifEmpty { null }
        // Which ask a tap on it is about, so that the session shows that one first.
        val asked = askOf(note)
        b.setContentIntent(open(context, note.machine, session, asked))
        if (what is NoteWhat.Finished) b.setAutoCancel(true)

        fun tap(act: String, value: String? = null, question: String? = null) =
            Tap(sealed, push, act, value, question)

        /**
         * A button that counts only on an unlocked phone: the system asks for the unlock. After a
         * phone that didn't, the button asks itself.
         */
        fun guarded(label: String, tap: Tap): NotificationCompat.Action = NotificationCompat.Action
            .Builder(0, label, if (ownPrompt) confirm(context, tap, note.body) else tap.service(context))
            .setAuthenticationRequired(!ownPrompt)
            .build()

        /**
         * The note that drops in from the top has one line of text above its buttons. A longer text
         * stands there whole and without them: opening the note brings them.
         */
        fun dropWhole() {
            if (fit.text(note.body, 1)) return
            val whole = RemoteViews(context.packageName, R.layout.notification_whole)
            whole.setTextViewText(R.id.title, note.title)
            whole.setTextViewText(R.id.body, note.body)
            b.setCustomHeadsUpContentView(whole)
        }

        fun openButton() {
            b.addAction(NotificationCompat.Action.Builder(0, context.getString(R.string.open), open(context, note.machine, session, asked)).build())
        }

        when (what) {
            is NoteWhat.Permission -> {
                b.addAction(
                    NotificationCompat.Action.Builder(0, context.getString(R.string.deny), tap(Tap.DENY).service(context)).build())
                if (fit.allows(note.body, note.cutOk, TEXT_LINES)) {
                    b.addAction(guarded(context.getString(R.string.allow), tap(Tap.ALLOW)))
                    dropWhole()
                } else {
                    openButton()
                }
            }
            is NoteWhat.Question -> {
                val choices = what.choices
                // Three buttons are all a notification has; more choices get a row of their own.
                val spare = if (what.free) 2 else 3
                val stacked = choices.size > spare
                val names = choices.map { it.name }
                val labels = names +
                    listOfNotNull(context.getString(R.string.reply).takeIf { what.free && !stacked })
                // Four only fit two to a row.
                val pairs = fit.pairs(names)
                // What the choices mean never costs a button. Here Android would cut it off without a sign.
                val means = choices.filter { it.detail.isNotEmpty() }
                val inFull = (listOf(note.body) + means.map { context.getString(R.string.choice_means, it.name, it.detail) })
                    .joinToString("\n")
                if (fit.text(inFull, TEXT_LINES)) b.setStyle(NotificationCompat.BigTextStyle().bigText(inFull))
                if (choices.size > 4 || choices.size == 4 && !pairs || !fit.buttons(labels, stacked) ||
                    !fit.text(note.body, if (stacked) ROW_LINES else TEXT_LINES)
                ) {
                    openButton()
                } else {
                    if (choices.size <= spare) {
                        for (choice in choices) b.addAction(guarded(choice.name, tap(Tap.CHOICE, choice.id, what.question)))
                        dropWhole()
                    } else {
                        val view = RemoteViews(
                            context.packageName,
                            if (pairs) R.layout.notification_choice_pairs
                            else R.layout.notification_choices,
                        )
                        view.setTextViewText(R.id.title, note.title)
                        view.setTextViewText(R.id.body, note.body)
                        listOf(R.id.c0, R.id.c1, R.id.c2, R.id.c3).forEachIndexed { i, slot ->
                            val choice = choices.getOrNull(i)
                            view.setViewVisibility(slot, if (choice == null) android.view.View.GONE else android.view.View.VISIBLE)
                            if (choice != null) {
                                view.setTextViewText(slot, if (fit.twoLines) meaning(choice) else choice.name)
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
                NotificationCompat.Action.Builder(0, context.getString(R.string.remove_phone), tap(Tap.REMOVE, what.phone).service(context))
                    .setAuthenticationRequired(true)
                    .build())
            is NoteWhat.Finished, NoteWhat.CodeUsed, is NoteWhat.Removed, is NoteWhat.Over, NoteWhat.Unknown -> {}
        }
        return b
    }

    /** An answer, and under it in small what it means, which ends in an ellipsis where it is longer. */
    private fun meaning(choice: NoteChoice): CharSequence {
        if (choice.detail.isEmpty()) return choice.name
        return SpannableString("${choice.name}\n${choice.detail}").apply {
            setSpan(StyleSpan(Typeface.BOLD), 0, choice.name.length, 0)
            setSpan(RelativeSizeSpan(0.85f), choice.name.length, length, 0)
        }
    }

    private fun confirm(context: Context, tap: Tap, what: String): PendingIntent = PendingIntent.getActivity(
        context,
        0,
        tap.into(Intent(context, ConfirmActivity::class.java)).putExtra(ConfirmActivity.WHAT, what),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
}
