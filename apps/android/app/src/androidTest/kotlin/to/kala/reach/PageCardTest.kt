// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.KalaTheme
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.AppModel
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.model.page
import to.kala.reach.ui.asks.AskCard
import uniffi.kr_core.CoreInterface
import uniffi.kr_wire.Answer
import uniffi.kr_wire.Ask
import uniffi.kr_wire.AskWhat

/** A page that somebody opened to read, on made-up computers that no other test has changed. */
class PageCardTest {
    @get:Rule val screen = createComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private val pressed = CopyOnWriteArrayList<String>()
    private val fake = FakeCore(app, "quiet")
    private val ref = SessionRef("studio", "claude")

    @After
    fun end() = scope.cancel()

    private fun page(name: String, seen: ULong, first: String, keys: List<String>): Ask = FakeData.menu(1, seen).copy(
        what = AskWhat.InTerminal(
            "Claude Code is waiting for you",
            listOf(first, "") + (1..60).map { "  Line $it of what this page says" } + "The last line",
            keys, seen, name,
        ),
    )

    private fun show(ask: Ask): AppModel {
        lateinit var model: AppModel
        screen.runOnUiThread {
            val core = object : CoreInterface by fake {
                override suspend fun answer(machine: String, ask: String, answer: Answer) {
                    pressed += (answer as Answer.Key).key
                }
            }
            fake.asks(listOf(ask))
            model = AppModel(app, core, Prefs(app), scope)
        }
        screen.setContent { KalaTheme { model.cards(ref).firstOrNull()?.let { AskCard(model, it, 0) } } }
        screen.waitUntil(5_000) { screen.onAllNodes(hasText(ask.page!!)).fetchSemanticsNodes().isNotEmpty() }
        return model
    }

    @Test
    fun itHasItsNameAndClosesAndWaitsForNobody() {
        val model = show(page("Usage", 1u, "Current session", listOf("esc", "left", "right")))
        screen.onAllNodes(hasText("waiting for you", substring = true)).assertCountEquals(0)
        screen.onNodeWithText("Current session", substring = true).assertIsDisplayed()
        assertEquals(emptyList<Any>(), screen.runOnUiThread { model.openAsks + model.asksToKeep })
        screen.onNodeWithContentDescription("Next tab").performClick()
        screen.waitUntil(5_000) { pressed.size == 1 }
        screen.onNodeWithText("Close").performClick()
        screen.waitUntil(5_000) { pressed.size == 2 }
        assertEquals(listOf("right", "esc"), pressed)
    }

    @Test
    fun aKeyBringsItsTopAndANewNumberLeavesItWhereItIsRead() {
        show(page("Usage", 1u, "Spent 1", listOf("esc", "pagedown")))
        screen.onNodeWithContentDescription("Page up").assertIsNotEnabled()
        val rows = screen.onNodeWithTag("page-rows")
        fun scrolled() = rows.fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange].value()
        rows.performTouchInput { swipeUp() }
        screen.waitForIdle()
        val at = scrolled()
        assertTrue("it doesn't scroll", at > 0f)
        screen.runOnUiThread { fake.asks(listOf(page("Usage", 2u, "Spent 2", listOf("esc", "pagedown")))) }
        screen.waitUntil(5_000) { screen.onAllNodes(hasText("Spent 2", substring = true)).fetchSemanticsNodes().isNotEmpty() }
        assertEquals(at, scrolled(), 0.5f)
        screen.onNodeWithContentDescription("Page down").performClick()
        screen.waitUntil(5_000) { pressed.size == 1 }
        screen.runOnUiThread { fake.asks(listOf(page("Usage", 3u, "Spent 3", listOf("esc", "pageup")))) }
        screen.waitUntil(5_000) { scrolled() == 0f }
    }
}
