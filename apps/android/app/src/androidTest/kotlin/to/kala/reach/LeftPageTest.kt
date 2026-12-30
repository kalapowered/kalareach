// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertNotEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef

/** A computer's page that is left before the list of its phones has come, as a tap on a notification does. */
@OptIn(ExperimentalTestApi::class)
class LeftPageTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun leavingItIsNoFailure() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            it.onActivity {
                val model = app.model(null)
                (model.core as FakeCore).phonesTake = 60_000
                model.go(Go.Machine("studio"))
            }
            try {
                screen.waitUntilAtLeastOneExists(hasText("Details"), 10_000)
                it.onActivity { app.model(null).go(Go.Open(SessionRef("studio", "claude"))) }
                screen.waitUntilAtLeastOneExists(hasTestTag("command-claude/model"), 10_000)
                screen.waitUntilDoesNotExist(hasText("Details"), 10_000)
                screen.waitForIdle()
                // Tests before this one may have left a line of their own.
                it.onActivity { assertNotEquals(app.getString(R.string.didnt_work), app.model(null).problem) }
            } finally {
                it.onActivity {
                    (app.model(null).core as FakeCore).phonesTake = 300
                    app.model(null).go(Go.Home)
                }
            }
        }
    }
}
