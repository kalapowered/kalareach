// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.KalaTheme
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.AppModel
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.ui.session.SessionScreen

/** The menu behind a session's title, over made-up computers that no other test has changed. */
@OptIn(ExperimentalTestApi::class)
class TitleMenuTest {
    @get:Rule val screen = createComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private lateinit var model: AppModel

    @Before
    fun open() {
        screen.runOnUiThread { model = AppModel(app, FakeCore(app, "quiet"), Prefs(app), scope) }
        screen.setContent { KalaTheme { SessionScreen(model, SessionRef("studio", "shell")) } }
        screen.waitUntilAtLeastOneExists(hasTestTag("title"), 10_000)
        screen.onNode(hasTestTag("title")).performClick()
        screen.waitUntilAtLeastOneExists(hasText("End session"), 10_000)
    }

    @After
    fun end() = scope.cancel()

    @Test
    fun whatAnAgentWasLastToldTellsItApart() {
        screen.onNode(hasText("Add a pricing page with all three plans.", substring = true)).assertExists()
    }
}
