// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The words the app says about times, folders, sizes and states.

package to.kala.reach.model

import android.content.Context
import android.content.res.Resources
import android.text.format.DateFormat
import android.text.format.DateUtils
import android.text.format.Formatter
import to.kala.reach.R
import uniffi.kr_wire.Os
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.SessionState
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.util.Date
import java.util.Locale

object Words {
    /** "40 s", "12 min", "3 h", "2 days". */
    fun span(res: Resources, millis: Long): String {
        val s = (millis / 1000).coerceAtLeast(0).toInt()
        return when {
            s < 60 -> res.getString(R.string.span_seconds, s.coerceAtLeast(1))
            s < 3600 -> res.getString(R.string.span_minutes, s / 60)
            s < 86_400 -> res.getString(R.string.span_hours, s / 3600)
            else -> res.getQuantityString(R.plurals.span_days, s / 86_400, s / 86_400)
        }
    }

    /** "just now", "5 min ago", "2 hours ago", "yesterday". */
    fun ago(res: Resources, then: ULong, now: Long): String {
        val s = ((now - then.toLong()) / 1000).coerceAtLeast(0).toInt()
        return when {
            s < 60 -> res.getString(R.string.just_now)
            s < 3600 -> res.getString(R.string.minutes_ago, s / 60)
            s < 86_400 -> res.getQuantityString(R.plurals.hours_ago, s / 3600, s / 3600)
            s < 172_800 -> res.getString(R.string.yesterday)
            else -> res.getQuantityString(R.plurals.days_ago, s / 86_400, s / 86_400)
        }
    }

    fun clock(context: Context, millis: ULong): String = DateFormat.getTimeFormat(context).format(Date(millis.toLong()))

    /** "08:13", "Yesterday 23:50" or "28 Dec, 23:50", and where something is [new], "New since 08:13" and so on. */
    fun moment(context: Context, at: Long, today: LocalDate, new: Boolean): String {
        val clock = clock(context, at.toULong())
        val time = when (Instant.ofEpochMilli(at).atZone(ZoneId.systemDefault()).toLocalDate()) {
            today -> clock
            today.minusDays(1) ->
                return context.getString(if (new) R.string.new_since_yesterday else R.string.yesterday_at, clock)
            else -> {
                // With the year where it is another one.
                val day = DateUtils.formatDateTime(context, at, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_MONTH)
                context.getString(R.string.day_at, day, clock)
            }
        }
        return if (new) context.getString(R.string.new_since, time) else time
    }

    /** "0.1 s", "12 s", "4 min". */
    fun took(res: Resources, millis: ULong): String =
        if (millis < 10_000uL) res.getString(R.string.span_tenths, String.format(Locale.getDefault(), "%.1f", millis.toDouble() / 1000))
        else span(res, millis.toLong())

    /** The home folder as `~`. */
    fun folder(path: String, home: String): String =
        if (home.isEmpty() || !(path == home || path.startsWith("$home/") || path.startsWith("$home\\"))) path
        else "~" + path.substring(home.length)

    /** Where a session is, in one word. */
    fun place(path: String, home: String): String = if (path == home) "~" else lastPart(path)

    fun lastPart(path: String): String =
        path.trimEnd('/', '\\').split('/', '\\').lastOrNull { it.isNotEmpty() } ?: path

    fun size(context: Context, bytes: ULong): String = Formatter.formatShortFileSize(context, bytes.toLong())

    fun os(res: Resources, os: Os): String = when (os) {
        Os.MAC -> "macOS"
        Os.LINUX -> "Linux"
        Os.WINDOWS -> "Windows"
        Os.OTHER -> res.getString(R.string.computer)
    }

    /** The word at the end of a row: "Working 12 min". */
    fun state(res: Resources, session: Session, now: Long): String = if (session.needsYou) {
        res.getString(R.string.needs_you)
    } else when (val s = session.state) {
        is SessionState.NeedsYou -> res.getString(R.string.needs_you)
        is SessionState.Working -> res.getString(R.string.working_for, span(res, now - s.since.toLong()))
        is SessionState.Finished ->
            res.getString(if (s.failed) R.string.failed_ago else R.string.done_ago, ago(res, s.at, now))
        // An agent with nothing to do is waiting for the person.
        is SessionState.Idle -> res.getString(if (session.isAgent) R.string.ready else R.string.idle)
        is SessionState.Unknown -> ""
    }

    /** What a session is called in a list: the program's name, or "Terminal". */
    fun name(res: Resources, session: Session): String {
        val title = session.title.trim()
        // A shell that runs nothing. A `kr` from before the plugins still calls it by its program, "zsh":
        // once none is left, the title alone says it.
        val idle = session.app == "shell" && !session.working && session.state !is SessionState.NeedsYou
        return when {
            idle -> res.getString(R.string.terminal)
            title.isNotEmpty() -> title
            session.kind == SessionKind.SHELL -> res.getString(R.string.terminal)
            else -> session.app ?: res.getString(R.string.terminal)
        }
    }
}

val Session.isAgent get() = kind == SessionKind.AGENT
val Session.working get() = state is SessionState.Working

/** A card waits for an answer, or a program for a password. */
val Session.needsYou get() = state is SessionState.NeedsYou || password != null
