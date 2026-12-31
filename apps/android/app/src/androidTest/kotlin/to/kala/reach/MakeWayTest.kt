// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.app.ActivityManager
import android.content.Intent
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.waitUntilAtLeastOneExists
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.LocalArrival
import to.kala.reach.design.MakesWay
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.NewSession
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.push.Notifications

/** Android ended the app while it was away, and brings back what was open. */
class MakeWayAgainTest {
    @get:Rule val screen = createComposeRule()

    /** No state: only what is composed anew reads another one. */
    private var arrival = 0L

    private fun madeAgain(tapped: Long, stillOpen: Boolean) {
        val again = StateRestorationTester(screen)
        again.setContent {
            CompositionLocalProvider(LocalArrival provides arrival) {
                var open by rememberSaveable { mutableStateOf(true) }
                if (open) {
                    BasicText("over the page")
                    MakesWay { open = false }
                }
            }
        }
        // The new process knows of a tap only what comes with it.
        arrival = tapped
        again.emulateSavedInstanceStateRestore()
        screen.waitForIdle()
        screen.onAllNodes(hasText("over the page")).assertCountEquals(if (stillOpen) 1 else 0)
    }

    @Test
    fun aTapThatCameFirstClosesIt() = madeAgain(tapped = 2_000, stillOpen = false)

    @Test
    fun withoutATapItIsThere() {
        // One of the process before.
        arrival = 1_000
        madeAgain(tapped = 0, stillOpen = true)
    }
}

/** Whatever was left open, a tapped notification shows its question, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class MakeWayTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val model get() = app.model(null)
    private val core get() = model.core as FakeCore
    private val claude = SessionRef("studio", "claude")
    private val card = hasTestTag("ask-card")

    private fun words(id: Int) = hasText(app.getString(id))
    private fun button(id: Int) = hasContentDescription(app.getString(id))

    private fun click(on: SemanticsMatcher) {
        screen.waitUntilAtLeastOneExists(on, 10_000)
        screen.onNode(on).performClick()
    }

    /** How many there are. The tap opens a page without a face first, and until that has gone none can be looked at. */
    private fun shown(what: SemanticsMatcher) =
        runCatching { screen.onAllNodes(what).fetchSemanticsNodes().size }.getOrNull()

    /** [leave] something over the page of the session, tap the notification, and the card is free. */
    private fun ActivityScenario<MainActivity>.check(over: SemanticsMatcher?, on: SessionRef = claude, leave: () -> Unit) {
        onActivity { core.asks(emptyList()); model.go(Go.Open(on)) }
        screen.waitUntilAtLeastOneExists(hasTestTag("command-claude/model"), 10_000)
        leave()
        if (over != null) screen.waitUntilAtLeastOneExists(over, 10_000)
        val ask = FakeData.change(false).copy(id = "over-${System.nanoTime()}", session = on.session)
        onActivity { core.asks(listOf(ask)) }
        screen.waitForIdle()
        val before = model.arrival
        tap(Notifications.open(app, on.machine, on.session, OpenAsk.key(on.machine, ask.id)))
        screen.waitUntil(10_000) { model.arrival > before && model.onScreen == on }
        screen.waitUntil(10_000) { (over == null || shown(over) == 0) && shown(card) == 1 }
        screen.waitForIdle()
        screen.onNode(card).assertIsDisplayed()
        screen.onNode(hasTestTag("allow")).assertIsDisplayed()
        // Only the page is there: a sheet, a menu and a dialog are each a root of their own.
        assertEquals(1, screen.onAllNodes(SemanticsMatcher.keyNotDefined(SemanticsProperties.TestTag) and isRoot).fetchSemanticsNodes().size)
    }

    private val isRoot = SemanticsMatcher("is a root") { it.isRoot }

    private fun inTheApp(test: ActivityScenario<MainActivity>.() -> Unit) {
        Prefs(app).askedNotifications = true
        shell("pm grant ${app.packageName} android.permission.CAMERA")
        // Android brings back what stood there before the phone was started again.
        app.getSystemService(ActivityManager::class.java).appTasks.forEach { it.finishAndRemoveTask() }
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            try {
                it.test()
            } finally {
                it.onActivity { core.asks(emptyList()); model.go(Go.Home); model.homeTab = 0 }
            }
        }
    }

    @Test
    fun sheetsMenusAndDialogsMakeWay() = inTheApp {
        check(hasTestTag("command-search")) { click(hasTestTag("all-commands")) }
        check(hasText("Sonnet", substring = true) and SemanticsMatcher.keyIsDefined(SemanticsActions.OnClick)) {
            click(hasTestTag("command-claude/model"))
        }
        check(words(R.string.choose_file)) { click(button(R.string.attach)) }
        check(words(R.string.end_session)) { click(hasTestTag("title")) }
        check(hasText("End this session?")) {
            click(hasTestTag("title"))
            click(words(R.string.end_session))
        }
        check(words(R.string.new_session)) { onActivity { model.newSession = NewSession("studio") } }
        check(hasTestTag("notification-offer")) { onActivity { model.offerNotifications = true } }
    }

    /** The line for a command is there again the next time its field is up. */
    @Test
    fun aLineBeingTypedIsKept() = inTheApp {
        // One at rest, which has the command.
        val resting = SessionRef("studio", runBlocking(Dispatchers.Main) { core.start("studio", "claude", null, false) })
        val tides = hasText("sea:tides") and SemanticsMatcher.keyIsDefined(SemanticsActions.OnLongClick)
        fun field() {
            click(hasTestTag("all-commands"))
            screen.waitUntilAtLeastOneExists(hasTestTag("command-search"), 10_000)
            screen.onNode(hasTestTag("command-search")).performTextInput("tides")
            click(tides)
        }
        check(hasTestTag("fill"), resting) {
            field()
            screen.waitUntilAtLeastOneExists(hasTestTag("fill"), 10_000)
            screen.onNode(hasTestTag("fill")).performTextInput("next monday")
        }
        onActivity { core.asks(emptyList()) }
        field()
        screen.waitUntilAtLeastOneExists(hasTestTag("fill") and hasText("next monday"), 10_000)
        click(words(R.string.cancel))
        runBlocking(Dispatchers.Main) { core.close(resting.machine, resting.session) }
    }

    @Test
    fun theKeyboardGoesAndTheWordsStay() = withKeyboard {
        inTheApp {
            fun keyboard(): Boolean {
                var up = false
                onActivity {
                    up = ViewCompat.getRootWindowInsets(it.window.decorView)!!.isVisible(WindowInsetsCompat.Type.ime())
                }
                return up
            }
            check(null) {
                click(hasTestTag("bar"))
                screen.waitUntil(10_000) { keyboard() }
                screen.onNode(hasTestTag("bar")).performTextInput("half a message")
            }
            screen.waitUntil(10_000) { !keyboard() }
            screen.onNode(hasTestTag("bar") and hasText("half a message")).assertIsDisplayed()
            screen.onNode(hasTestTag("bar")).performTextClearance()

            // On the page of another session.
            val codex = SessionRef("studio", "codex")
            check(null) {
                onActivity { model.go(Go.Open(codex)) }
                screen.waitUntil(10_000) { model.onScreen == codex }
                screen.waitForIdle()
                click(hasTestTag("bar"))
                screen.waitUntil(10_000) { keyboard() }
                screen.onNode(hasTestTag("bar")).performTextInput("for the other one")
            }
            screen.waitUntil(10_000) { !keyboard() }
            onActivity { model.go(Go.Open(codex)) }
            screen.waitUntilAtLeastOneExists(hasTestTag("bar") and hasText("for the other one"), 10_000)
            screen.onNode(hasTestTag("bar")).performTextClearance()
        }
    }

    /** Pages of the app itself, also one opened from the session. */
    @Test
    fun otherPagesMakeWay() = inTheApp {
        for (page in listOf(
            Go.File("studio", FakeData.HOME + "/work/shop/README.md", "README.md", "text/markdown"),
            Go.Web("studio", 3000, ""), Go.Account, Go.Machine("studio"), Go.Pair(scan = true),
        )) {
            check(null) {
                onActivity { model.go(page) }
                screen.waitUntil(10_000) { model.onScreen == null }
            }
        }
        check(null) { onActivity { model.go(Go.Home); model.homeTab = 1 } }
    }

    /** The choosers of the phone stand on the app's own, and go with what lies over its page. */
    @Test
    fun thePickersOfThePhoneMakeWay() = inTheApp {
        fun top() = app.getSystemService(ActivityManager::class.java).appTasks.first().taskInfo!!.topActivity!!.className
        for (item in listOf(R.string.choose_file, R.string.photo_library, R.string.take_photo)) {
            check(null) {
                click(button(R.string.attach))
                click(words(item))
                val until = System.currentTimeMillis() + 10_000
                while (top() == MainActivity::class.java.name && System.currentTimeMillis() < until) Thread.sleep(100)
                assertTrue(app.getString(item), top() != MainActivity::class.java.name)
                Thread.sleep(1_500)
            }
            assertEquals(MainActivity::class.java.name, top())
        }
    }
}
