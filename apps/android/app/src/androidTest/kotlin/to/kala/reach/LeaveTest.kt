// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.Manifest
import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performSemanticsAction
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.Prefs
import uniffi.kr_wire.Failure
import uniffi.kr_wire.When
import uniffi.kr_wire.Why

/** What was on its way when the app was left, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class LeaveTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val notices = app.getSystemService(NotificationManager::class.java)

    /** The notifications about the made-up computer, each with its title and words. */
    private fun said() = notices.activeNotifications.map {
        it.notification.extras.getCharSequence(Notification.EXTRA_TITLE).toString() to
            it.notification.extras.getCharSequence(Notification.EXTRA_TEXT).toString()
    }.filter { it.first.endsWith("on Studio Mac") }

    private fun until(millis: Long, there: () -> Boolean) {
        val until = System.currentTimeMillis() + millis
        while (!there() && System.currentTimeMillis() < until) Thread.sleep(100)
    }

    /** Opens the app on a made-up computer that nothing reaches. */
    private fun leaving(block: (ActivityScenario<MainActivity>, FakeCore) -> Unit) {
        if (Build.VERSION.SDK_INT >= 33) {
            InstrumentationRegistry.getInstrumentation().uiAutomation
                .grantRuntimePermission(app.packageName, Manifest.permission.POST_NOTIFICATIONS)
        }
        // No offer of notifications over the question.
        Prefs(app).askedNotifications = true
        notices.cancelAll()
        // What an earlier run has settled or told, about questions and messages with these same ids.
        val noted = app.getSharedPreferences("push", Context.MODE_PRIVATE)
        noted.edit().apply { noted.all.keys.filter { it.startsWith("done.") || it.startsWith("at.msg.") }.forEach(::remove) }.commit()
        // One made-up computer serves every test of a run, whichever scenario the first one chose.
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity {
                // An earlier test on a fresh phone may have left the offer up in the one model.
                app.model(null).offerNotifications = false
                core = (app.model(null).core as FakeCore).apply { outOfReach() }
            }
            try {
                block(it, core)
            } finally {
                it.moveToState(Lifecycle.State.RESUMED)
                it.onActivity { core.inReach() }
            }
        }
    }

    @Test
    fun aMessageThatWaitsIsSaidAndTheWordGoesWhenTheAppIsOpened() = leaving { scenario, core ->
        screen.waitUntilAtLeastOneExists(hasText("Studio Mac", substring = true), 10_000)
        scenario.onActivity { core.say("studio", "claude", 0uL, "Also run the tests.", emptyList(), When.NOW) }
        scenario.moveToState(Lifecycle.State.CREATED)
        // The process counts as away a moment after its last screen stops.
        Thread.sleep(2_000)
        assertTrue("the app is away and its message isn't gone", core.active)
        until(30_000) { said().isNotEmpty() }
        assertEquals("Your message hasn’t been sent yet. Open the app to send it.", said().single().second)

        assertFalse("the wait is over", core.active)

        scenario.moveToState(Lifecycle.State.RESUMED)
        until(5_000) { said().isEmpty() }
        assertEquals(emptyList<Pair<String, String>>(), said())

        // Left again with the message still there: it gets its time again, and isn't said twice.
        scenario.moveToState(Lifecycle.State.CREATED)
        Thread.sleep(2_000)
        assertTrue("the message gets no more time", core.active)
        until(30_000) { !core.active }
        assertEquals(emptyList<Pair<String, String>>(), said())

        // That it has failed since is news.
        scenario.moveToState(Lifecycle.State.RESUMED)
        scenario.moveToState(Lifecycle.State.CREATED)
        Thread.sleep(2_000)
        scenario.onActivity { core.waiting[0] = core.waiting[0].copy(failed = Failure(Why.GONE, "That session has ended.")) }
        until(10_000) { said().isNotEmpty() }
        assertEquals("That session has ended.", said().single().second)
    }

    @Test
    fun anAnswerOnItsWayKeepsTheConnectionsUpAndSaysThatItDidNotArrive() = leaving { it, core ->
        val allow = hasContentDescription("Allow: ", substring = true)
        screen.waitUntilAtLeastOneExists(allow, 10_000)
        // The card takes no tap before its buttons have stood still for a moment, and a touch that
        // the test makes up has no time on the phone's clock: it is pressed as a screen reader does.
        screen.waitForIdle()
        Thread.sleep(1_000)
        screen.onNode(allow).performSemanticsAction(SemanticsActions.OnClick)
        it.moveToState(Lifecycle.State.CREATED)

        // The process counts as away a moment after its last screen stops.
        Thread.sleep(2_000)
        assertTrue("the app is away and its answer isn't through", core.active)
        core.givesUp.complete(Unit)
        until(10_000) { said().isNotEmpty() }
        assertEquals("Can't reach Studio Mac. Check that it is on and online.", said().single().second)
        Thread.sleep(500)
        assertFalse("nothing is left to send", core.active)
    }
}
