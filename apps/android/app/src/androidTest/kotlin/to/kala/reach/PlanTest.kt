// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.text.TextLayoutResult
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Prefs

/** A plan that waits for Allow, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class PlanTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun nothingOfAPlanIsOutOfViewAtTheSide() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity { core = (app.model(null).core as FakeCore).apply { asks(listOf(FakeData.plan())) } }
            try {
                val card = hasAnyAncestor(hasTestTag("needs-you"))
                for (words in listOf("ssh deploy@prod", "41,208")) {
                    val part = card and hasText(words, substring = true)
                    screen.waitUntilAtLeastOneExists(part, 10_000)
                    val laid = mutableListOf<TextLayoutResult>()
                    screen.onNode(part, useUnmergedTree = true).fetchSemanticsNode()
                        .config[SemanticsActions.GetTextLayoutResult].action!!(laid)
                    assertFalse("$words is cut", laid.single().hasVisualOverflow)
                }
                val aside = SemanticsMatcher.keyIsDefined(SemanticsProperties.HorizontalScrollAxisRange)
                val hidden = screen.onAllNodes(card and aside, useUnmergedTree = true).fetchSemanticsNodes()
                    .map { node -> node.config[SemanticsProperties.HorizontalScrollAxisRange].maxValue() }
                assertEquals(emptyList<Float>(), hidden.filter { width -> width > 0f })
            } finally {
                it.onActivity { core.asks(emptyList()) }
            }
        }
    }
}
