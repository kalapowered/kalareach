// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Rule
import org.junit.Test
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef

/** The keyboard under a conversation, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class KeyboardTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun aFingerOnTheConversationPutsItAway() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            fun up(): Boolean {
                var up = false
                it.onActivity { open ->
                    up = ViewCompat.getRootWindowInsets(open.window.decorView)?.isVisible(WindowInsetsCompat.Type.ime()) == true
                }
                return up
            }
            it.onActivity { app.model(null).go(Go.Open(SessionRef("studio", "claude"))) }
            try {
                val field = hasSetTextAction()
                screen.waitUntilAtLeastOneExists(field, 10_000)
                screen.onNode(field).performClick()
                screen.onNode(field).performTextInput("half a thought")
                screen.waitUntil("the keyboard didn't come up", 10_000) { up() }
                screen.onNode(hasTestTag("conversation")).performTouchInput { swipeDown(startY = centerY, endY = bottom, durationMillis = 400) }
                screen.waitUntil("the keyboard is still up", 10_000) { !up() }
                screen.waitUntilAtLeastOneExists(field and hasText("half a thought"), 5_000)
                // The other tests find the session without a draft.
                screen.onNode(field).performTextClearance()
            } finally {
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }
}
