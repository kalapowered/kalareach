// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.model

import androidx.compose.runtime.Composable
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable

/** What the system keeps of a draft while the app is gone. Its files don't outlive the app. */
class Kept(val text: String, val over: ULong?, val awaited: String?, val files: List<String>)

/** As many characters as all drafts together may have: the system ends an app that gives it too much. */
private const val MOST = 20_000

/** Keeps every half-written message through the end of the process, whatever is on the screen by then. */
@Composable
fun KeepDrafts(model: AppModel) {
    rememberSaveable(saver = drafts(model)) { model }
}

internal fun drafts(model: AppModel) = Saver<AppModel, ArrayList<ArrayList<Any?>>>(
    save = {
        var room = MOST
        val all = ArrayList<ArrayList<Any?>>()
        for ((ref, kept) in model.drafts()) {
            // Only the one that doesn't fit is left out.
            if (kept.text.length > room) continue
            room -= kept.text.length
            all += arrayListOf(ref.machine, ref.session, kept.text, kept.over?.toLong(), kept.awaited, ArrayList(kept.files))
        }
        all
    },
    restore = { saved ->
        for (one in saved) {
            @Suppress("UNCHECKED_CAST")
            val kept = Kept(one[2] as String, (one[3] as Long?)?.toULong(), one[4] as String?, one[5] as List<String>)
            model.keep(SessionRef(one[0] as String, one[1] as String), kept)
        }
        model
    },
)
