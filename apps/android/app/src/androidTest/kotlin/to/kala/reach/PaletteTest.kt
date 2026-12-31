// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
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
    fun aRowKeepsItsOwnMenuWhileTheComputerCantBeReached() = inClaudeCode { activity, core ->
        activity.onActivity { core.reaches(false) }
        try {
            openList()
            screen.waitUntilAtLeastOneExists(inList("Model: Opus"), 10_000)
            screen.onNode(inList("Model: Opus")).performTouchInput { longClick() }
            screen.waitUntilAtLeastOneExists(hasText("Hide"), 5_000)
        } finally {
            activity.onActivity { core.reaches(true) }
        }
    }

    /** Two rows, read downwards, and the list has the same order. A new pin comes after the older one in both. */
    @Test
    fun theRowsAndTheListHaveOneOrder() = inClaudeCode { activity, core ->
        val (model, mode, effort) = listOf("Model: Opus" to "model", "Mode: Ask first" to "mode", "Effort: Medium" to "effort")
        val ultracode = "Turn on Ultracode" to "ultracode"
        assertOrder(model, mode, effort, ultracode)
        try {
            activity.onActivity { core.pin("claude/model", true) }
            openList()
            screen.waitUntilAtLeastOneExists(inList(ultracode.first), 10_000)
            screen.onNode(inList(ultracode.first)).performTouchInput { longClick() }
            screen.waitUntilAtLeastOneExists(hasText("Pin"), 5_000)
            screen.onNode(hasText("Pin")).performClick()
            assertOrder(model, ultracode, mode, effort)
        } finally {
            activity.onActivity {
                core.pin("claude/model", false)
                core.pin("claude/ultracode", false)
            }
        }
    }

    private fun assertOrder(vararg commands: Pair<String, String>) {
        screen.waitForIdle()
        val row = commands.map { (_, id) -> screen.onNode(hasTestTag("command-claude/$id")).getBoundsInRoot() }
        assertEquals("the second stands under the first", row[0].left, row[1].left)
        assertTrue("$row", row[0].top < row[1].top)
        assertEquals("the third stands beside the first", row[0].top, row[2].top)
        assertTrue("$row", row[0].right < row[2].left)
        assertEquals("the fourth stands beside the second", row[1].top, row[3].top)
        if (screen.onAllNodes(hasTestTag("command-search")).fetchSemanticsNodes().isEmpty()) return
        val list = commands.map { (name, _) -> screen.onNode(inList(name)).getBoundsInRoot().top }
        assertEquals(list.sorted(), list)
    }

    /** A row of the list, unlike a button above the bar, has a long press. */
    private fun inList(name: String) = hasText(name) and SemanticsMatcher.keyIsDefined(SemanticsActions.OnLongClick)

    private fun openList() {
        screen.waitUntilAtLeastOneExists(hasTestTag("all-commands"), 10_000)
        screen.onNode(hasTestTag("all-commands")).performClick()
    }

    private fun inClaudeCode(test: (ActivityScenario<MainActivity>, FakeCore) -> Unit) {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity {
                val model = app.model(null)
                core = model.core as FakeCore
                model.go(Go.Open(SessionRef("studio", "claude")))
            }
            screen.waitUntilAtLeastOneExists(hasTestTag("command-claude/model"), 10_000)
            try {
                test(it, core)
            } finally {
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }
}
