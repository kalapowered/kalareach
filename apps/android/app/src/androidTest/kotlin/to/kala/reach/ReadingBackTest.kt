// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.AppModel
import to.kala.reach.model.ConversationStore
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.model.Words
import uniffi.kr_wire.Item
import uniffi.kr_wire.RunState
import uniffi.kr_wire.What

/** The times in a conversation, and where the person stopped reading it, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class ReadingBackTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private lateinit var ref: SessionRef
    private val list = hasTestTag("conversation")
    private val newSince = hasTestTag("new-since")
    private val up = hasContentDescription(app.getString(R.string.go_to_stopped))
    private val down = hasContentDescription(app.getString(R.string.go_to_end))

    private val model get() = app.model(null)
    private val core get() = model.core as FakeCore

    /** Runs [block] on the page of a session where other agents are led, read to its end. */
    private fun read(atOnce: Int = Int.MAX_VALUE, block: (ActivityScenario<MainActivity>) -> Unit) {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            ref = SessionRef("studio", runBlocking(Dispatchers.Main) { core.start("studio", "claude", null, false) })
            it.onActivity {
                core.atOnce = atOnce
                core.conversation(ref.machine, ref.session, FakeData.lead())
            }
            try {
                screen.waitUntil(5_000) { model.session(ref) != null }
                open(it)
                block(it)
            } finally {
                it.moveToState(Lifecycle.State.RESUMED)
                it.onActivity {
                    model.go(Go.Home)
                    core.atOnce = Int.MAX_VALUE
                    core.pageTakes = 60
                }
                screen.waitUntilDoesNotExist(list, 10_000)
                runBlocking(Dispatchers.Main) { core.close(ref.machine, ref.session) }
            }
        }
    }

    /** Opens the page and looks at it for long enough to have read its end. */
    private fun open(scenario: ActivityScenario<MainActivity>) {
        scenario.onActivity { model.go(Go.Open(ref)) }
        screen.waitUntilAtLeastOneExists(list, 10_000)
        screen.waitForIdle()
        screen.mainClock.advanceTimeBy(1_500)
        screen.waitForIdle()
    }

    /** The app is left, [rows] come, and it is there again. */
    private fun away(scenario: ActivityScenario<MainActivity>, rows: Int) = away(scenario) { FakeData.since(100, rows) }

    private fun away(scenario: ActivityScenario<MainActivity>, rows: () -> List<Item>) {
        scenario.moveToState(Lifecycle.State.CREATED)
        scenario.onActivity { comes(rows()) }
        scenario.moveToState(Lifecycle.State.RESUMED)
        screen.waitForIdle()
    }

    private fun leave(scenario: ActivityScenario<MainActivity>) {
        scenario.onActivity { model.go(Go.Back) }
        screen.waitUntilDoesNotExist(list, 10_000)
    }

    /** A step of forty minutes that has ended now. */
    private fun ran(n: Int) =
        FakeData.item(n, What.Ran("Long check", "", RunState.GOOD, "", false, null, 2_400_000uL, null, ""), 0)

    private fun comes(rows: List<Item>) = core.comes(ref.machine, ref.session, rows)

    private fun bounds(of: SemanticsMatcher) = screen.onNode(of).getUnclippedBoundsInRoot()

    private fun none(what: SemanticsMatcher) = assertTrue(screen.onAllNodes(what).fetchSemanticsNodes().isEmpty())

    @Test
    fun oneTapGoesToWhereThePersonStoppedAndOneBack() = read { scenario ->
        none(newSince)
        away(scenario, 60)
        // The page is at its newest row, and the new ones begin far above it.
        screen.waitUntilExactlyOneExists(up, 5_000)
        none(newSince)
        screen.onNode(hasText("Check part 159")).assertExists()

        screen.onNode(up).performClick()
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        val gap = bounds(newSince).top - bounds(list).top
        // Where the first row of a list starts, with the line's own room above it.
        assertTrue("$gap", gap.value in 0f..45f)
        screen.onNode(hasText("Report 100.", substring = true)).assertExists()
        screen.waitUntilExactlyOneExists(down, 5_000)
        none(up)

        screen.onNode(down).performClick()
        screen.waitUntilDoesNotExist(down, 5_000)
        screen.waitForIdle()
        // It was there, so the button doesn't come again.
        screen.mainClock.advanceTimeBy(1_500)
        none(up)

        // The next time there is nothing new.
        leave(scenario)
        open(scenario)
        none(up)
        screen.onNode(list).performScrollToNode(hasText("Report 100.", substring = true))
        none(newSince)
    }

    @Test
    fun whoScrollsUpHasOnlyTheWayBackToTheEnd() = read { scenario ->
        away(scenario, 60)
        screen.waitUntilExactlyOneExists(up, 5_000)
        screen.onNode(list).performTouchInput { swipeDown() }
        screen.waitUntilExactlyOneExists(down, 5_000)
        screen.waitUntilDoesNotExist(up, 5_000)
    }

    @Test
    fun whoOnlyPassesByHasNotReadIt() = read { scenario ->
        away(scenario, 60)
        screen.waitUntilExactlyOneExists(up, 5_000)
        leave(scenario)
        open(scenario)
        screen.waitUntilExactlyOneExists(up, 5_000)
        // Now it is read.
        leave(scenario)
        open(scenario)
        none(up)
    }

    @Test
    fun whoLeavesHalfWayFindsThePlaceAgain() = read { scenario ->
        away(scenario, 60)
        screen.waitUntilExactlyOneExists(up, 5_000)
        screen.mainClock.advanceTimeBy(1_500)
        screen.onNode(up).performClick()
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.waitForIdle()
        leave(scenario)
        open(scenario)
        screen.waitUntilExactlyOneExists(up, 5_000)
        assertEquals(100uL, model.conversation(ref).newSince?.place)
    }

    @Test
    fun aShortWayUpHasAWayBackToo() = read { scenario ->
        fun notes(first: Int, rows: Int) = List(rows) { FakeData.item(first + it, What.Note("Agent ${first + it} is done.", false), 1) }
        away(scenario) { notes(100, 2) }
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.mainClock.advanceTimeBy(1_500)
        screen.waitForIdle()
        fun top(n: Int) = bounds(hasText("Agent $n is done.")).top.value
        // The line above them is just out of view, by less than the commands are high.
        val rows = (bounds(list).let { it.bottom - it.top }.value / (top(101) - top(100))).toInt() + 1
        away(scenario) { notes(200, rows) }
        screen.waitUntilExactlyOneExists(up, 5_000)
        screen.onNode(up).performClick()
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.waitUntilExactlyOneExists(down, 5_000)
        screen.onNode(down).performClick()
        screen.waitUntilDoesNotExist(down, 5_000)
        none(up)
    }

    @Test
    fun whatCameWhileTheTerminalWasInFrontIsNew() = read { scenario ->
        screen.onNode(hasText(app.getString(R.string.terminal))).performClick()
        screen.waitUntilDoesNotExist(list, 10_000)
        scenario.onActivity { comes(FakeData.since(100, 60)) }
        screen.waitForIdle()
        screen.onNode(hasText(app.getString(R.string.conversation))).performClick()
        screen.waitUntilExactlyOneExists(up, 5_000)
        assertEquals(100uL, model.conversation(ref).newSince?.place)
    }

    @Test
    fun aLongStepIsNewSinceThePersonLeft() = read { scenario ->
        val left = System.currentTimeMillis()
        away(scenario) { listOf(ran(100)) }
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        assertTrue(model.conversation(ref).newSince!!.since >= left)
    }

    @Test
    fun whatCameUnderAnotherPageIsNewToo() = read { scenario ->
        away(scenario, 3)
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.mainClock.advanceTimeBy(1_500)
        screen.waitForIdle()
        scenario.onActivity {
            model.go(Go.File(ref.machine, "/Users/riley/work/shop/Checkout.tsx", "Checkout.tsx", "text/plain"))
        }
        screen.waitUntilDoesNotExist(list, 10_000)
        scenario.onActivity { comes(listOf(FakeData.item(200, What.Wrote("Meanwhile.", false), 0))) }
        scenario.onActivity { model.go(Go.Back) }
        screen.waitUntilAtLeastOneExists(hasText("Meanwhile."), 10_000)
        screen.waitUntil(5_000) { model.conversation(ref).newSince?.place == 200uL }
        screen.waitUntilExactlyOneExists(newSince, 5_000)
    }

    @Test
    fun aLineStaysWhereThePersonReadsWhenMoreComesLate() = read { scenario ->
        away(scenario, 3)
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.mainClock.advanceTimeBy(1_500)
        away(scenario, 0)
        screen.onNode(list).performTouchInput { swipeDown() }
        screen.waitUntilExactlyOneExists(down, 5_000)
        scenario.onActivity { comes(listOf(FakeData.item(200, What.Wrote("Late.", false), 30))) }
        screen.waitUntil(5_000) { model.conversation(ref).items.last().place == 200uL }
        screen.waitForIdle()
        assertEquals(100uL, model.conversation(ref).newSince?.place)
    }

    @Test
    fun whatFitsOnThePageNeedsNoButton() = read { scenario ->
        away(scenario, 3)
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.mainClock.advanceTimeBy(700)
        none(up)
        none(down)
    }

    @Test
    fun whatComesBeforeThePersonsEyesIsNotNew() = read { scenario ->
        away(scenario, 0)
        scenario.onActivity { comes(listOf(FakeData.item(100, What.Wrote("Here it is.", false), 0))) }
        screen.waitUntilExactlyOneExists(hasText("Here it is."), 5_000)
        none(newSince)
        none(up)
        // Also what began long before.
        screen.mainClock.advanceTimeBy(1_500)
        screen.waitForIdle()
        away(scenario, 0)
        scenario.onActivity { comes(listOf(ran(101))) }
        screen.waitUntilExactlyOneExists(hasText("Long check"), 5_000)
        none(newSince)
    }

    @Test
    fun aPageLoadedAboveMovesNothing() = read(atOnce = 40) { scenario ->
        away(scenario, 30)
        screen.waitUntilExactlyOneExists(up, 5_000)
        screen.onNode(up).performClick()
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        // The rows above it are asked for now, sixty at a time, and one more waits below.
        val before = bounds(newSince).top
        screen.waitUntil(10_000) { model.conversation(ref).items.size > 80 }
        scenario.onActivity { comes(listOf(FakeData.item(300, What.Wrote("Later.", false), 0))) }
        screen.waitUntil(5_000) { model.conversation(ref).items.last().place == 300uL }
        screen.waitForIdle()
        assertEquals(before.value, bounds(newSince).top.value, 1f)
    }

    @Test
    fun whereThePersonStoppedIsLookedForInEarlierPages() = read(atOnce = 40) { scenario ->
        away(scenario, 100)
        screen.waitUntilExactlyOneExists(up, 10_000)
        screen.onNode(up).performClick()
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.onNode(hasText("Report 100.", substring = true)).assertExists()
    }

    @Test
    fun whoLeavesWhileItIsLookedForFindsThePlaceNextTime() = read(atOnce = 40) { scenario ->
        core.pageTakes = 800
        away(scenario, 400)
        // The end is in front of the person for long enough, and nothing says yet that there is more.
        screen.mainClock.advanceTimeBy(1_500)
        screen.waitForIdle()
        none(up)
        leave(scenario)
        core.pageTakes = 60
        open(scenario)
        screen.waitUntilExactlyOneExists(up, 10_000)
        screen.onNode(up).performClick()
        screen.waitUntilExactlyOneExists(newSince, 5_000)
        screen.onNode(hasText("Report 100.", substring = true)).assertExists()
    }

    @Test
    fun aPageOpenedFromTheMiddleComesBackThere() = read { scenario ->
        val row = hasText("Report 28.", substring = true)
        screen.onNode(list).performScrollToNode(row)
        screen.waitForIdle()
        val before = bounds(row).top.value
        scenario.onActivity {
            model.go(Go.File(ref.machine, "/Users/riley/work/shop/Checkout.tsx", "Checkout.tsx", "text/plain"))
        }
        screen.waitUntilDoesNotExist(list, 10_000)
        scenario.onActivity { model.go(Go.Back) }
        screen.waitUntilExactlyOneExists(row, 10_000)
        assertEquals(before, bounds(row).top.value, 1f)
    }

    @Test
    fun whereThePersonStoppedOutlivesTheApp() = read { scenario ->
        scenario.moveToState(Lifecycle.State.CREATED)
        lateinit var after: ConversationStore
        scenario.onActivity {
            comes(FakeData.since(100, 60))
            after = AppModel(app, core, app.prefs, app.scope).conversation(ref)
            after.show()
        }
        scenario.moveToState(Lifecycle.State.RESUMED)
        screen.waitUntil(5_000) { after.items.size > 60 }
        scenario.onActivity {
            assertEquals(100uL, after.newSince?.place)
            after.hide()
        }
    }

    @Test
    fun anotherDayIsNamed() {
        val today = LocalDate.of(2026, 12, 31)
        fun words(day: LocalDate, new: Boolean): String {
            val at = LocalDateTime.of(day, java.time.LocalTime.of(23, 50)).atZone(ZoneId.systemDefault()).toInstant()
            return Words.moment(app, at.toEpochMilli(), today, new)
        }
        val clock = Words.clock(app, LocalDateTime.of(today, java.time.LocalTime.of(23, 50)).atZone(ZoneId.systemDefault()).toInstant().toEpochMilli().toULong())
        assertEquals(clock, words(today, new = false))
        assertEquals("New since $clock", words(today, new = true))
        assertEquals("Yesterday $clock", words(today.minusDays(1), new = false))
        assertEquals("New since yesterday $clock", words(today.minusDays(1), new = true))
        val before = words(today.minusDays(3), new = false)
        assertTrue(before, "28" in before && before.endsWith(", $clock"))
        assertEquals("New since $before", words(today.minusDays(3), new = true))
        assertTrue("2025" in words(today.minusYears(1), new = false))
    }
}
