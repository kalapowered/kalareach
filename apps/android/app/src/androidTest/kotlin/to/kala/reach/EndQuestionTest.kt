// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.KalaTheme
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.AppModel
import to.kala.reach.model.Ending
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.ui.EndQuestion

/** What is said before a session ends, on made-up computers that no other test has changed. */
@OptIn(ExperimentalTestApi::class)
class EndQuestionTest {
    @get:Rule val screen = createComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    @After
    fun end() = scope.cancel()

    private val later = hasText("You can continue this conversation later.", substring = true)

    private fun ask(ref: SessionRef) {
        lateinit var model: AppModel
        lateinit var ending: Ending
        screen.runOnUiThread {
            model = AppModel(app, FakeCore(app, "quiet"), Prefs(app), scope)
            ending = model.beforeEnd(ref, model.session(ref)!!)!!
        }
        screen.setContent { KalaTheme { EndQuestion(model, ending) {} } }
        screen.waitUntilAtLeastOneExists(hasText("End this session?"), 5_000)
    }

    @Test
    fun anAgentThatCanTakeItsConversationUpAgainSaysSoAlsoAtWork() {
        ask(SessionRef("studio", "claude"))
        screen.onNode(later).assertExists()
    }

    @Test
    fun aCommandInAShellDoesNot() {
        ask(SessionRef("box", "build"))
        // It is called what the list calls it, not by its last words.
        screen.onNode(hasText("cargo build stops.", substring = true)).assertExists()
        screen.onAllNodes(later).assertCountEquals(0)
    }
}
