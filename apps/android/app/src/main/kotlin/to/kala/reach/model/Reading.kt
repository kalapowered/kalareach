// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// When the rows of a conversation came, and where the person stopped reading.

package to.kala.reach.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.util.TimeZone
import org.json.JSONArray
import org.json.JSONObject
import uniffi.kr_wire.Item
import uniffi.kr_wire.RunState
import uniffi.kr_wire.What

/** A time line stands where another ten minutes of the clock begin. */
private const val TEN_MINUTES = 600_000L

/** By so much a row may be older than the one that was read last, and still have come after it. */
private const val SLACK = 60_000L

/** So long it is kept where the person stopped. */
const val THIRTY_DAYS = 30 * 86_400_000L

/**
 * When it came, or null where nobody knows. A step that is over has the time of its end, and may have
 * run beside all that stands below it.
 */
val Item.began: Long?
    get() {
        val at = at.toLong().takeIf { it > 0 }
        val ran = what as? What.Ran ?: return at
        val took = ran.took?.toLong() ?: return at.takeUnless { ran.state == RunState.STOPPED }
        return at?.minus(took)
    }

/** A message that waits has no place yet. */
val Item.stands: Boolean get() = (what as? What.Said)?.let { !it.queued && !it.held } ?: true

/** Its time is that of its beginning. The others change in their place, and then have the time of that. */
private val Item.firm: Boolean
    get() = when (val what = what) {
        is What.Said, is What.Wrote, is What.Thought, is What.Note -> true
        is What.Ran -> what.took != null
        else -> false
    }

/** Which ten minutes of the clock it is. Not every zone is whole hours away from the others. */
private fun tens(time: Long) = (time + TimeZone.getDefault().getOffset(time)) / TEN_MINUTES

/** So many rows are looked at for a clock that is a little behind. */
private const val NEAR = 8

/** The time above each row that has one. What was once decided stays, so that nothing moves under a thumb. */
class RowTimes {
    private val times = HashMap<String, Long?>()
    private val lines = HashMap<String, Long?>()

    /** What waits has no time, and gets none once it is sent, or deleted, also if it wasn't in view until then. */
    fun came(items: List<Item>) {
        for (item in items) if (!item.stands) {
            times[item.id] = null
            lines[item.id] = null
        }
    }

    /**
     * The time above the [n]th of these [rows], the oldest first, if it came in another ten minutes than
     * the one before it. With [older] ones to load, the first row isn't the start. [since]: when what
     * runs in a shell was started, as its row has the time of its last output.
     */
    fun above(rows: List<Item>, n: Int, older: Boolean, since: Long? = null): Long? {
        val item = rows[n]
        if (item.id in lines) return lines[item.id]
        val time = time(rows, n, since)
        val last = last(rows, n) { time(rows, it, since) }
        if (last == null && older) return null
        val line = time?.takeIf { last == null || tens(last) != tens(it) }
        lines[item.id] = line
        return line
    }

    private inline fun last(rows: List<Item>, n: Int, time: (Int) -> Long?): Long? {
        for (i in n - 1 downTo 0) if (rows[i].stands) time(i)?.let { return it }
        return null
    }

    private fun time(rows: List<Item>, n: Int, since: Long?, near: Int = NEAR): Long? {
        val item = rows[n]
        if (item.id in times) return times[item.id]
        val runs = since?.takeIf { (item.what as? What.Ran)?.state == RunState.RUNNING }
        var time = runs ?: item.began
        if (time != null && runs == null && !item.firm) {
            // What stands below it came earlier: this is the time of its last change.
            val next = (n + 1..rows.lastIndex).firstNotNullOfOrNull { i -> rows[i].takeIf { it.firm && it.stands }?.began }
            if (next != null && next < time) time = null
        }
        if (time != null && near > 0) {
            // A clock that is a little behind isn't another time. A record that was read back is.
            val last = last(rows, n) { time(rows, it, since, near - 1) }
            if (last != null && last - time in 1 until TEN_MINUTES) time = last
        }
        if (near == NEAR) times[item.id] = time
        return time
    }
}

/** The end of a conversation was last in view at the time [at], with this [row] at the [place], which came at [time]. */
data class Stopped(val row: String, val place: ULong, val time: Long, val at: Long) {
    fun json(): JSONObject = JSONObject().put("row", row).put("place", place.toLong()).put("time", time).put("at", at)

    /** Whether [items] reach back as far as this. */
    fun isIn(items: List<Item>) = items.isEmpty() || items.first().place <= place || items.any { it.id == row }

    /** The first of [items] that came after it, but for the person's own words, which are nothing new. */
    fun next(items: List<Item>): Item? {
        val from = items.lastOrNull { it.id == row }?.place ?: place
        return items.asReversed().asSequence().takeWhile { it.place > from }.filter { item ->
            // What is read back of an older conversation comes now, but isn't new. A step may have begun
            // long before it is told, with its end.
            val old = item.at > 0uL && item.at.toLong() < time - SLACK
            item.what !is What.Said && !old
        }.lastOrNull()
    }

    companion object {
        fun of(json: JSONObject) =
            Stopped(json.getString("row"), json.getLong("place").toULong(), json.getLong("time"), json.getLong("at"))

        fun write(all: Map<SessionRef, Stopped>): String = JSONArray(
            all.map { (ref, stopped) -> stopped.json().put("machine", ref.machine).put("session", ref.session) },
        ).toString()

        /** What another version wrote in another shape is worth no failure. */
        fun read(text: String?): Map<SessionRef, Stopped> = runCatching {
            val all = JSONArray(text ?: "[]")
            List(all.length()) { all.getJSONObject(it) }
                .associate { SessionRef(it.getString("machine"), it.getString("session")) to of(it) }
        }.getOrDefault(emptyMap())
    }
}

/** What came while the person was away starts at this [place]: they last looked at the time [since], and stopped [at] that row. */
class NewSince(val place: ULong, val since: Long, val at: Stopped) {
    /** The person has had it on the screen since. */
    var seen by mutableStateOf(false)
}
