// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_wire.AskWhat

/** The card of a change, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class ChangeCardTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun aChangeThatFitsKeepsClearOfTheButtons() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity {
                val model = app.model(null)
                val change = FakeData.change(seeFirst = false)
                val what = (change.what as AskWhat.Permission).copy(diff = "@@ -1 +1 @@\n-old\n+new\n")
                core = (model.core as FakeCore).apply { asks(listOf(change.copy(what = what))) }
                model.go(Go.Open(SessionRef("studio", "claude")))
            }
            try {
                val box = SemanticsMatcher("the box that opens the whole change") { node ->
                    node.config.getOrNull(SemanticsActions.OnClick)?.label == app.getString(R.string.show_all)
                }
                screen.waitUntilAtLeastOneExists(box, 10_000)
                screen.waitForIdle()
                val end = screen.onNode(box).fetchSemanticsNode().boundsInRoot.bottom
                val deny = screen.onNode(hasContentDescription("Deny: ", substring = true)).fetchSemanticsNode().boundsInRoot.top
                val least = 8 * app.resources.displayMetrics.density
                assertTrue("${deny - end} px between the change and its buttons", deny - end >= least - 1)
            } finally {
                it.onActivity {
                    core.asks(emptyList())
                    app.model(null).go(Go.Home)
                }
            }
        }
    }
}
