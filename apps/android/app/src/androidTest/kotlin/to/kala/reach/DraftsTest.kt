// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.runtime.saveable.SaverScope
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Test
import to.kala.reach.model.Kept
import to.kala.reach.model.SessionRef
import to.kala.reach.model.drafts

/** Half-written messages through the end of the app. */
class DraftsTest {
    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun aDraftThatIsTooLongTakesNoOtherWithIt() {
        InstrumentationRegistry.getInstrumentation().runOnMainSync {
            val model = app.model("held")
            val saver = drafts(model)
            val sessions = List(4) { SessionRef("studio", "draft-$it") }
            // The order they are kept in is nobody's to choose, so each of them is the long one once.
            for (long in sessions) {
                for (ref in sessions) {
                    model.keep(ref, Kept(if (ref == long) "x".repeat(20_001) else "half of it", null, null, emptyList()))
                }
                val saved = with(saver) { SaverScope { true }.save(model) }!!
                sessions.forEach(model::forget)
                saver.restore(saved)
                assertEquals(sessions.toSet() - long, model.drafts().keys intersect sessions.toSet())
                sessions.forEach(model::forget)
            }
        }
    }
}
