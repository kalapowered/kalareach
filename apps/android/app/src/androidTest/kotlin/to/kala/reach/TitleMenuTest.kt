// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Assert.assertEquals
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

    @Test
    fun aComputerThatIsOffIsLeftOut() {
        screen.waitUntilAtLeastOneExists(hasText("build-box", substring = true), 5_000)
        screen.onAllNodes(hasText("MacBook Air", substring = true)).assertCountEquals(0)
        screen.onNode(hasText("End session")).performScrollTo()

        val off = model.machines.first(model::isShut)
        val open = SessionRef(off.machine.id, off.sessions.first().id)
        assertEquals(listOf(open), model.sessionsFrom(open).filter { it.machine == off.machine.id })
    }
}
