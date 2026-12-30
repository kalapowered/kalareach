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
import org.junit.Rule
import org.junit.Test
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef

/** Stop is there while an agent works and its computer offers one, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class StopTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val stop = hasTestTag("stop")

    @Test
    fun stopIsThereWhileItIsOffered() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            it.onActivity { app.model(null).go(Go.Open(SessionRef("studio", "codex"))) }
            try {
                screen.waitUntilExactlyOneExists(stop, 10_000)
                screen.onNode(stop).performClick()
                screen.waitUntilAtLeastOneExists(hasText("Stopped"), 10_000)
                screen.waitUntilDoesNotExist(stop, 10_000)
                screen.onNode(hasTestTag("command-codex/model")).assertExists()
            } finally {
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }
}
