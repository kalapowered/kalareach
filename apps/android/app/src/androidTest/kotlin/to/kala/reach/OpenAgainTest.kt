// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef

/** A tap on a notification of the session that is open, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class OpenAgainTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val button = hasTestTag("command-claude/model")

    @Test
    fun thePageStaysAndShowsTheConversation() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            val open = { it.onActivity { app.model(null).go(Go.Open(SessionRef("studio", "claude"))) } }
            open()
            try {
                screen.waitUntilAtLeastOneExists(button, 10_000)
                val page = screen.onNode(button).fetchSemanticsNode().id
                open()
                screen.waitForIdle()
                assertEquals("a new page would blink", page, screen.onNode(button).fetchSemanticsNode().id)

                screen.onNode(hasText("Terminal")).performClick()
                screen.waitUntilDoesNotExist(button, 10_000)
                open()
                screen.waitUntilAtLeastOneExists(button, 10_000)
            } finally {
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }
}
