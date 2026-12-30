// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef

/** The list of all commands, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class PaletteTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun aRowKeepsItsOwnMenuWhileTheComputerCantBeReached() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity {
                val model = app.model(null)
                core = model.core as FakeCore
                core.reaches(false)
                model.go(Go.Open(SessionRef("studio", "claude")))
            }
            try {
                screen.waitUntilAtLeastOneExists(hasTestTag("all-commands"), 10_000)
                screen.onNode(hasTestTag("all-commands")).performClick()
                // A row of the list, unlike a button of the line below, has a long press.
                val row = hasText("Model", substring = true) and SemanticsMatcher.keyIsDefined(SemanticsActions.OnLongClick)
                screen.waitUntilAtLeastOneExists(row, 10_000)
                screen.onAllNodes(row).onFirst().performTouchInput { longClick() }
                screen.waitUntilAtLeastOneExists(hasText("Hide"), 5_000)
            } finally {
                it.onActivity {
                    core.reaches(true)
                    app.model(null).go(Go.Home)
                }
            }
        }
    }
}
