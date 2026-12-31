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
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.model.WantedAsk
import to.kala.reach.push.Notifications
import uniffi.kr_wire.Ask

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
            model.wantAsk = WantedAsk(claude, OpenAsk.key("studio", opened.id))
            model.go(Go.Open(claude))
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
            model.wantAsk = WantedAsk(claude, OpenAsk.key("studio", opened.id))
            model.go(Go.Open(claude))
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
            model.wantAsk = WantedAsk(claude, OpenAsk.key("studio", ask.id))
            model.go(Go.Open(claude))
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
}
