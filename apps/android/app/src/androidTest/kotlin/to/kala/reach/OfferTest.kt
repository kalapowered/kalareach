// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.Prefs

/** The offer of notifications, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class OfferTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    private fun open(block: (ActivityScenario<MainActivity>) -> Unit) {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            screen.waitUntilAtLeastOneExists(hasText("Studio Mac", substring = true), 10_000)
            block(it)
        }
    }

    @Test
    fun aQuestionWaitsForTheAnswerToTheOfferOfNotifications() = open {
        val model = app.model(null)
        val core = model.core as FakeCore
        try {
            it.onActivity {
                model.offerNotifications = true
                core.outOfReach()
            }
            screen.waitUntilAtLeastOneExists(hasTestTag("notification-offer"), 10_000)
            screen.waitUntil(5_000) { model.asksToShow.isNotEmpty() }
            screen.waitForIdle()
            screen.onNodeWithTag("needs-you").assertDoesNotExist()

            it.onActivity { model.offerNotifications = false }
            screen.waitUntilAtLeastOneExists(hasTestTag("needs-you"), 5_000)
        } finally {
            it.onActivity {
                model.offerNotifications = false
                core.inReach()
            }
        }
    }
}
