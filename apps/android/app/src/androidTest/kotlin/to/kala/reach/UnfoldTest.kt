// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef

/** What is opened by a tap in a conversation, which is laid out from its end, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class UnfoldTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    private fun open(session: String, block: () -> Unit) {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            it.onActivity { app.model(null).go(Go.Open(SessionRef("studio", session))) }
            try {
                screen.waitUntilAtLeastOneExists(hasTestTag("conversation"), 10_000)
                screen.waitForIdle()
                block()
            } finally {
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }

    private fun top(of: SemanticsMatcher) = screen.onNode(of).getUnclippedBoundsInRoot().top.value

    /** Opens the row [step], for which there is room below, and closes it again: it stays under the finger, over [inside]. */
    private fun opensBelow(step: SemanticsMatcher, inside: SemanticsMatcher) {
        val before = top(step)
        screen.onNode(step).performClick()
        screen.waitUntilExactlyOneExists(inside, 10_000)
        screen.waitForIdle()
        assertEquals(before, top(step), 1f)
        assertTrue(top(inside) > before)

        screen.onNode(step).performClick()
        screen.waitUntilDoesNotExist(inside, 10_000)
        screen.waitForIdle()
        assertEquals(before, top(step), 1f)
    }

    @Test
    fun aStepOfAShortConversation() = open("codex") {
        opensBelow(hasText("Ran cargo test retry"), hasText("running 3 tests", substring = true))
    }

    @Test
    fun aStepFurtherUp() = open("claude") {
        val step = hasText("Edited") and hasText("Checkout.tsx")
        screen.onNode(hasTestTag("conversation")).performScrollToNode(step)
        screen.waitForIdle()
        opensBelow(step, hasText("Open the file"))
    }

    @Test
    fun allOfAnOutputAtTheEnd() = open("shell") {
        val command = hasText("npm test")
        val buttons = top(hasTestTag("all-commands"))
        screen.onNode(hasText("48 lines, show all")).performClick()
        screen.waitUntilExactlyOneExists(hasText("handles case 1\n", substring = true), 10_000)
        screen.waitForIdle()
        // It doesn't fit, so the row stands at the top, with the line that names its folder.
        assertTrue(top(command) - top(hasTestTag("conversation")) in 0f..60f)
        // They stay, or all above them would move.
        assertEquals(buttons, top(hasTestTag("all-commands")), 1f)
    }
}
