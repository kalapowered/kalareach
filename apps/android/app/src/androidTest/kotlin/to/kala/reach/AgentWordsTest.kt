// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipe
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.KalaTheme
import to.kala.reach.design.LocalArrival
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.AppModel
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.ui.session.SessionScreen
import uniffi.kr_wire.RunState
import uniffi.kr_wire.What

/** What agents say to each other, on made-up computers that no other test has changed. */
@OptIn(ExperimentalTestApi::class)
class AgentWordsTest {
    @get:Rule val screen = createComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    private val fake = FakeCore(app, "agents")
    private lateinit var model: AppModel
    private val report = hasText("Subagent finished: Check the page of orders")
    private val top = hasText("The page of orders is safe, but two of its calls are slow.")
    private val all = hasText("Show all")
    private val end = hasText("That is all that I found.")

    @Before
    fun open() {
        Prefs(app).askedNotifications = true
        screen.runOnUiThread { model = AppModel(app, fake, Prefs(app), scope) }
        screen.setContent {
            CompositionLocalProvider(LocalArrival provides model.arrival) {
                KalaTheme { SessionScreen(model, SessionRef("studio", "claude")) }
            }
        }
        screen.waitUntilAtLeastOneExists(hasText("Both are done.", substring = true), 10_000)
        screen.waitForIdle()
    }

    @After
    fun end() = scope.cancel()

    private fun bounds(of: SemanticsMatcher) = screen.onNode(of).getUnclippedBoundsInRoot()

    private fun opens(row: SemanticsMatcher, words: SemanticsMatcher) {
        screen.onNode(row).performClick()
        screen.waitUntilExactlyOneExists(words, 10_000)
        screen.waitForIdle()
    }

    @Test
    fun aMessageIsWrappedAndOpensInPlace() {
        val row = hasText("Message to reviewer: The branch is ready")
        val words = hasText("The branch discounts is ready for you.", substring = true)
        val before = bounds(row).top.value
        opens(row, words)
        assertEquals(before, bounds(row).top.value, 1f)
        val (page, paragraph) = bounds(hasTestTag("conversation")) to bounds(words)
        assertTrue("a paragraph runs out of the page", paragraph.right <= page.right)
        assertTrue("a paragraph stands on one line", (paragraph.bottom - paragraph.top).value > 50)
        screen.onNode(row).performClick()
        screen.waitUntilDoesNotExist(words, 10_000)
        screen.waitForIdle()
        assertEquals(before, bounds(row).top.value, 1f)
    }

    @Test
    fun aReportGoesFromItsTopToItsEnd() {
        opens(report, top)
        screen.onNode(top).assertIsDisplayed()
        screen.onNode(all).performScrollTo()
        // It takes its time, and the page is moved meanwhile.
        fake.outputs = CompletableDeferred()
        val last = hasText("Order 8")
        val stood = bounds(last).top.value
        screen.onNode(all).performClick()
        screen.waitUntilExactlyOneExists(hasText("Getting the rest"), 10_000)
        screen.waitForIdle()
        assertEquals("the page moved while it waits", stood, bounds(last).top.value, 1f)
        screen.onNode(hasTestTag("conversation")).performTouchInput { swipe(center, center + Offset(0f, 200f), 300) }
        screen.waitForIdle()
        val before = bounds(last).top.value
        fake.outputs.complete(Unit)
        screen.waitUntilExactlyOneExists(end, 10_000)
        screen.waitForIdle()
        assertEquals("the page jumped", before, bounds(last).top.value, 1f)
        screen.onAllNodes(all).assertCountEquals(0)

        // Closed and opened again it is all there.
        screen.onNode(report).performScrollTo().performClick()
        screen.waitUntilDoesNotExist(end, 10_000)
        opens(report, end)
    }

    /** Hundreds of paragraphs at once would hold up the app. */
    @Test
    fun aVeryLongReportHasAPageOfItsOwn() {
        fake.report = FakeData.report(300)
        opens(report, top)
        screen.onNode(all).performScrollTo().performClick()
        screen.waitUntilExactlyOneExists(hasText("Order 9"), 10_000)
        screen.waitForIdle()
        screen.onAllNodes(hasText("Order 300")).assertCountEquals(0)
        screen.onNode(all).performScrollTo().performClick()
        val page = hasTestTag("words")
        screen.waitUntilExactlyOneExists(top and hasAnyAncestor(page), 10_000)
        screen.onNode(page).performScrollToNode(end)
        screen.onNode(end).assertIsDisplayed()
        // A notification that is tapped now opens the page under it.
        screen.runOnUiThread { model.makeWay() }
        screen.waitUntilDoesNotExist(page, 10_000)
    }

    /** Such as an old one, of which the computer keeps less. */
    @Test
    fun aShortStartStaysWhereItIsWhenItGoesOn() {
        fake.says("claude", "item-4", What.Ran(
            "Subagent finished: Check the page of orders", "", RunState.GOOD, "The page is safe.", true, null, null, null, "", true,
        ))
        opens(report, hasText("The page is safe."))
        val before = bounds(report).top.value
        screen.onNode(all).performClick()
        screen.waitUntilExactlyOneExists(end, 10_000)
        screen.waitForIdle()
        assertEquals("the page jumped", before, bounds(report).top.value, 1f)
    }

    /** An agent's row opens to what it was told, and later to its report. */
    @Test
    fun whatCameForAnOlderTextIsNotShown() {
        opens(report, top)
        screen.onNode(all).performScrollTo()
        fake.outputs = CompletableDeferred()
        screen.onNode(all).performClick()
        screen.waitUntilExactlyOneExists(hasText("Getting the rest"), 10_000)
        val other = hasText("Now it is another report.")
        fake.says("claude", "item-4", What.Ran(
            "Subagent finished: Check the page of orders", "", RunState.GOOD, "Now it is another report.", true, null, null,
            null, "", true,
        ))
        screen.waitUntilExactlyOneExists(other, 10_000)
        fake.outputs.complete(Unit)
        screen.waitForIdle()
        screen.waitUntilExactlyOneExists(all, 10_000)
        screen.onNode(other).assertExists()
        screen.onAllNodes(end).assertCountEquals(0)
    }
}
