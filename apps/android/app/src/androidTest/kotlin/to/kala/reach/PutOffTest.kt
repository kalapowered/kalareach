// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.waitUntilAtLeastOneExists
import androidx.compose.ui.test.waitUntilDoesNotExist
import androidx.compose.ui.test.waitUntilExactlyOneExists
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ProcessLifecycleOwner
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.JoinKind
import to.kala.reach.model.JoinRequest
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.push.Notifications
import uniffi.kr_wire.Ask
import uniffi.kr_wire.AskOver

/** A question comes over the page until somebody says "Not now", on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class PutOffTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val sheet = hasTestTag("needs-you")

    private fun question(id: String) = FakeData.change(false).copy(id = "$id-${System.nanoTime()}")

    private fun open(block: (ActivityScenario<MainActivity>, FakeCore) -> Unit) {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity {
                app.model(null).go(Go.Home)
                core = app.model(null).core as FakeCore
            }
            try {
                block(it, core)
            } finally {
                it.onActivity { core.asks(emptyList()) }
            }
        }
    }

    private fun FakeCore.now(vararg asks: Ask) = screen.runOnUiThread { asks(asks.toList()) }

    private fun awayAndBack(scenario: ActivityScenario<MainActivity>) {
        val whole = ProcessLifecycleOwner.get().lifecycle
        scenario.moveToState(Lifecycle.State.CREATED)
        // Android takes a moment to say so of the app.
        while (whole.currentState != Lifecycle.State.CREATED) Thread.sleep(50)
        scenario.moveToState(Lifecycle.State.RESUMED)
    }

    @Test
    fun aQuestionThatWasPutOffStaysDownForGood() = open { scenario, core ->
        val first = question("first")
        core.now(first)
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        // Nothing was said to it, so it is there again.
        awayAndBack(scenario)
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        screen.onNode(hasAnyAncestor(sheet) and hasText(app.getString(R.string.not_now))).performClick()
        screen.waitUntilDoesNotExist(sheet, 10_000)

        awayAndBack(scenario)
        screen.waitForIdle()
        screen.onNode(sheet).assertDoesNotExist()
        // It still waits on its row, and a tap there leads to it.
        val row = hasTestTag("session-${first.session}")
        screen.waitUntilExactlyOneExists(row, 10_000)

        // The app was ended, and starts.
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
        screen.runOnUiThread {
            val again = AppModel(app, FakeCore(app, "held").apply { asks(listOf(first)) }, Prefs(app), scope)
            assertEquals(listOf(first.id), again.openAsks.map { it.ask.id })
            assertTrue(again.asksToShow.isEmpty())
        }
        scope.cancel()

        // `kr` starts again: for a moment nothing waits, and then the same question does.
        core.now()
        core.now(first)
        screen.waitForIdle()
        screen.onNode(sheet).assertDoesNotExist()

        core.now(first, question("second"))
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        // Only one is new.
        screen.onNode(hasAnyAncestor(sheet) and hasText(app.getString(R.string.one_of, 2))).assertDoesNotExist()
        screen.onNode(hasAnyAncestor(sheet) and hasText(app.getString(R.string.not_now))).performClick()
        screen.waitUntilDoesNotExist(sheet, 10_000)

        screen.onNode(row).performClick()
        screen.waitUntilAtLeastOneExists(hasTestTag("ask-card"), 10_000)
    }

    /** A swipe down, and a look at the conversation, are a "Not now" as well. */
    @Test
    fun aQuestionThatWasSwipedDownOrOpenedStaysDown() = open { scenario, core ->
        core.now(question("swiped"))
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        screen.waitForIdle()
        shell("input keyevent KEYCODE_BACK")
        screen.waitUntilDoesNotExist(sheet, 10_000)
        awayAndBack(scenario)
        screen.waitForIdle()
        screen.onNode(sheet).assertDoesNotExist()

        core.now(question("opened"))
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        screen.onNode(hasAnyAncestor(sheet) and hasText(app.getString(R.string.open_conversation))).performClick()
        screen.waitUntilExactlyOneExists(hasTestTag("ask-card"), 10_000)
        scenario.onActivity { app.model(null).go(Go.Home) }
        awayAndBack(scenario)
        screen.waitForIdle()
        screen.onNode(sheet).assertDoesNotExist()
    }

    /** Another session's question has waited longer, and would come over the card that was opened. */
    @Test
    fun nothingComesOverTheAskOfATappedNotification() = open { scenario, core ->
        val model = app.model(null)
        val claude = SessionRef("studio", "claude")
        val older = question("older").copy(session = "codex", since = FakeData.ago(600))
        val opened = question("opened").copy(session = claude.session)
        core.now(older)
        screen.waitUntilExactlyOneExists(sheet, 10_000)

        // As a tapped notification does, which knows the ask before the list has it.
        core.reaches(false)
        scenario.onActivity {
            model.opened(claude, OpenAsk.key("studio", opened.id))
        }
        screen.waitUntilDoesNotExist(sheet, 10_000)
        core.now(older, opened)
        core.reaches(true)
        screen.waitUntilExactlyOneExists(hasTestTag("ask-card"), 10_000)
        Thread.sleep(1_000)
        screen.onNode(sheet).assertDoesNotExist()
        // What does not rise here has the banner of the system.
        screen.runOnIdle { assertTrue(Notifications.inApp.isEmpty()) }

        // Its turn comes once the opened one is over, or its page is left.
        scenario.onActivity { model.go(Go.Home) }
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        scenario.onActivity {
            model.opened(claude, OpenAsk.key("studio", opened.id))
        }
        screen.waitUntilDoesNotExist(sheet, 10_000)
        core.now(older)
        screen.waitUntilExactlyOneExists(sheet, 10_000)
    }

    /** Right after a start of `kr` the first list can come without the ask of the notification. */
    @Test
    fun aTappedAskHasAMomentToCome() = open { scenario, core ->
        val model = app.model(null)
        val claude = SessionRef("studio", "claude")
        val older = question("older").copy(session = "codex", since = FakeData.ago(600))
        fun tapped(ask: Ask) = scenario.onActivity {
            model.opened(claude, OpenAsk.key("studio", ask.id))
        }
        core.now(older)
        screen.waitUntilExactlyOneExists(sheet, 10_000)

        // It comes some seconds later.
        val late = question("late").copy(session = claude.session)
        tapped(late)
        screen.waitUntilDoesNotExist(sheet, 10_000)
        Thread.sleep(4_000)
        screen.onNode(sheet).assertDoesNotExist()
        core.now(older, late)
        screen.waitUntilExactlyOneExists(hasTestTag("ask-card"), 10_000)
        screen.onNode(sheet).assertDoesNotExist()
        core.now(older)
        screen.waitUntilExactlyOneExists(sheet, 10_000)

        // It was answered at the computer before the tap, and never comes.
        tapped(question("gone").copy(session = claude.session))
        screen.waitUntilDoesNotExist(sheet, 10_000)
        Thread.sleep(10_000)
        screen.onNode(sheet).assertDoesNotExist()
        screen.waitUntilExactlyOneExists(sheet, 10_000)
    }

    /** Two wait in one session. What the person has just read on the notification is what Allow is for. */
    @Test
    fun theTappedOneComesBeforeAnOlderOneOfItsSession() = open { scenario, core ->
        val model = app.model(null)
        val claude = SessionRef("studio", "claude")
        val older = question("older").copy(session = claude.session, since = FakeData.ago(600))
        val tapped = FakeData.migration().copy(id = "tapped-${System.nanoTime()}", session = claude.session)
        val card = hasTestTag("ask-card")
        val ofTapped = hasText("npm run migrate", substring = true) and hasAnyAncestor(card)
        val terminal = hasText(app.getString(R.string.terminal))
        core.now(older)
        scenario.onActivity { model.go(Go.Open(claude)) }
        screen.waitUntilExactlyOneExists(card, 10_000)
        screen.onNode(ofTapped).assertDoesNotExist()

        for (inTerminal in listOf(false, true)) {
            core.now(older)
            if (inTerminal) {
                screen.onNode(terminal).performClick()
                screen.waitUntilExactlyOneExists(sheet, 10_000)
            }
            // The push was faster than the list.
            scenario.onActivity { model.opened(claude, OpenAsk.key("studio", tapped.id)) }
            screen.waitUntilDoesNotExist(sheet, 10_000)
            screen.waitForIdle()
            screen.onNode(card).assertDoesNotExist()
            core.now(older, tapped)
            screen.waitUntilExactlyOneExists(ofTapped, 10_000)
            screen.onNode(sheet).assertDoesNotExist()
        }
        core.now(older)
        screen.waitUntilDoesNotExist(ofTapped, 10_000)
        screen.waitUntilExactlyOneExists(card, 10_000)
    }

    @Test
    fun notNowInTheTerminalLetsTheNextOneCome() = open { scenario, core ->
        val model = app.model(null)
        val claude = SessionRef("studio", "claude")
        val older = question("older").copy(session = "codex", since = FakeData.ago(600))
        val tapped = question("tapped").copy(session = claude.session)
        core.now(older, tapped)
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        scenario.onActivity { model.opened(claude, OpenAsk.key("studio", tapped.id)) }
        screen.waitUntilExactlyOneExists(hasTestTag("ask-card"), 10_000)
        screen.onNode(hasText(app.getString(R.string.terminal))).performClick()
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        val next = hasAnyAncestor(sheet) and hasText("~/work/shop", substring = true)
        screen.runOnIdle { assertEquals(listOf(tapped.id), model.asksToShow.map { it.ask.id }) }
        screen.onNode(hasAnyAncestor(sheet) and hasText(app.getString(R.string.not_now))).performClick()
        screen.waitUntil(10_000) { model.asksToShow.map { it.ask.id } == listOf(older.id) }
        screen.waitUntilExactlyOneExists(next, 10_000)
    }

    /** `kr` has just started: its first list is without the question, which then comes under another name. */
    @Test
    fun aTappedAskThatComesBackUnderAnotherNameHoldsTheOthersBack() = open { scenario, core ->
        val model = app.model(null)
        val claude = SessionRef("studio", "claude")
        val older = question("older").copy(session = "codex", since = FakeData.ago(600))
        val tapped = question("tapped").copy(session = claude.session)
        core.now(older, tapped)
        screen.waitUntilExactlyOneExists(sheet, 10_000)
        core.reaches(false)
        scenario.onActivity { model.opened(claude, OpenAsk.key("studio", tapped.id)) }
        screen.waitUntilExactlyOneExists(hasTestTag("ask-card"), 10_000)
        // The core says so just before the list that no longer has it.
        scenario.onActivity { model.askOver("studio", tapped.id, AskOver.Gone) }
        core.now(older)
        core.reaches(true)
        Thread.sleep(2_000)
        screen.onNode(sheet).assertDoesNotExist()
        core.now(older, tapped.copy(id = "again-${System.nanoTime()}"))
        screen.waitUntilExactlyOneExists(hasTestTag("ask-card"), 10_000)
        // Also once the time for it to come is over.
        Thread.sleep(16_000)
        screen.onNode(sheet).assertDoesNotExist()
        core.now(older)
        screen.waitUntilExactlyOneExists(sheet, 10_000)
    }

    /** What the account offers waits for the question that a notification opened. */
    @Test
    fun anOfferWaitsForTheTappedOne() = open { scenario, core ->
        val model = app.model(null)
        val claude = SessionRef("studio", "claude")
        val tapped = question("tapped").copy(session = claude.session)
        val device = FakeData.account("account").devices.first { it.computer }
        core.now(tapped)
        scenario.onActivity { model.opened(claude, OpenAsk.key("studio", tapped.id)) }
        screen.waitUntilExactlyOneExists(hasTestTag("ask-card"), 10_000)
        scenario.onActivity { model.join = JoinRequest(JoinKind.Computer(device), offered = true) }
        Thread.sleep(1_000)
        screen.onNode(hasTestTag("join")).assertDoesNotExist()
        core.now()
        screen.waitUntilExactlyOneExists(hasTestTag("join"), 10_000)
        scenario.onActivity { model.join = null }
    }
}
