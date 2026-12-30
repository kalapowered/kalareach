// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import android.content.Context
import org.junit.Rule
import org.junit.Test

/** The messages that waited when an agent was stopped, on the made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class HeldMessageTest {
    @get:Rule val screen = createEmptyComposeRule()

    private fun button(item: String, name: String) =
        screen.onNode(hasContentDescription(name) and hasAnyAncestor(hasTestTag("held-$item")))

    @Test
    fun aHeldMessageIsSentOrDeletedOrSaysWhyNot() {
        val app = ApplicationProvider.getApplicationContext<Context>()
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            screen.waitUntilAtLeastOneExists(hasText("Codex"), 10_000)
            screen.onNode(hasText("Codex")).performClick()
            screen.waitUntilExactlyOneExists(hasText("And tag the release."), 10_000)

            button("item-7", "Send this message").performClick()
            screen.waitUntilExactlyOneExists(hasText("written in another conversation", substring = true), 5_000)

            button("item-6", "Send this message").performClick()
            screen.waitUntilDoesNotExist(hasTestTag("held-item-6"), 5_000)
            screen.waitUntilExactlyOneExists(hasText("Also bump the version in the changelog."), 5_000)

            button("item-7", "Delete this message").performClick()
            screen.waitUntilExactlyOneExists(hasText("Delete this message?"), 5_000)
            screen.onNode(hasText("Delete message")).performClick()
            screen.waitUntilDoesNotExist(hasText("And tag the release."), 5_000)
        }
    }
}
