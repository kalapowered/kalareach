// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs

/** The app opened by a tap on a notification, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class FirstPageTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun theSessionComesFirstAndMachinesLiesUnderIt() {
        Prefs(app).askedNotifications = true
        val tap = Intent(app, MainActivity::class.java).putExtra("fake", "held")
            .putExtra(MainActivity.OPEN_MACHINE, "studio").putExtra(MainActivity.OPEN_SESSION, "claude")
        // Nothing moves on by itself, so what is composed first is all there is.
        screen.mainClock.autoAdvance = false
        ActivityScenario.launch<MainActivity>(tap).use {
            try {
                screen.waitUntilAtLeastOneExists(hasText("Conversation"), 10_000)
                assertTrue(screen.onAllNodes(hasTestTag("new-session")).fetchSemanticsNodes().isEmpty())
                screen.mainClock.autoAdvance = true
                it.onActivity { app.model(null).go(Go.Back) }
                screen.waitUntilAtLeastOneExists(hasTestTag("new-session"), 10_000)
            } finally {
                screen.mainClock.autoAdvance = true
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }
}
