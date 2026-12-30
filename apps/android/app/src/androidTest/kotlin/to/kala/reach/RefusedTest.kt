// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import android.os.ParcelFileDescriptor
import android.view.View
import android.view.WindowInsets
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.CompletableDeferred
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_wire.Ask
import uniffi.kr_wire.What

/** A message that is refused while a question is open, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class RefusedTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    private fun shell(command: String): String {
        val out = InstrumentationRegistry.getInstrumentation().uiAutomation.executeShellCommand(command)
        return ParcelFileDescriptor.AutoCloseInputStream(out).bufferedReader().use { it.readText().trim() }
    }

    private val card = hasContentDescription("Allow: ", substring = true)
    private val why = hasText("Nothing was sent", substring = true)

    /** Opens a conversation with the keyboard up. */
    private fun typing(asks: List<Ask>, block: (ActivityScenario<MainActivity>, FakeCore) -> Unit) {
        Prefs(app).askedNotifications = true
        val keyboard = shell("settings get secure show_ime_with_hard_keyboard")
        shell("settings put secure show_ime_with_hard_keyboard 1")
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            lateinit var view: View
            it.onActivity { activity ->
                view = activity.window.decorView
                val model = app.model(null)
                core = (model.core as FakeCore).apply { asks(asks) }
                model.go(Go.Open(SessionRef("studio", "claude")))
            }
            try {
                screen.waitUntilAtLeastOneExists(hasTestTag("send"), 10_000)
                if (asks.isNotEmpty()) screen.waitUntilAtLeastOneExists(card, 10_000)
                screen.onNode(hasSetTextAction()).performClick()
                screen.waitUntil("the keyboard is up", 10_000) { view.rootWindowInsets.isVisible(WindowInsets.Type.ime()) }
                block(it, core)
            } finally {
                it.onActivity {
                    core.refuses.complete(Unit)
                    core.waits = false
                    core.asks(emptyList())
                    app.model(null).go(Go.Home)
                }
                shell("settings put secure show_ime_with_hard_keyboard $keyboard")
            }
        }
    }

    private fun send(words: String) {
        screen.onNode(hasSetTextAction()).performTextInput(words)
        // While Claude Code asks, "Add to queue" stands beside it, and that is not refused.
        screen.onNode(hasTestTag("send-now")).performClick()
    }

    private fun refusalIsInView() {
        screen.waitUntilAtLeastOneExists(why, 10_000)
        screen.waitForIdle()
        screen.onNode(why).assertIsDisplayed()
        screen.onNode(hasText("Send again")).assertIsDisplayed()
    }

    @Test
    fun aRefusedMessageIsInViewBesideTheCardWithTheKeyboardUp() = typing(listOf(FakeData.plan())) { it, core ->
        send("refuse this")
        refusalIsInView()

        // It stays under the card when the next question takes that one's place.
        it.onActivity { core.asks(listOf(FakeData.migration())) }
        screen.waitUntilAtLeastOneExists(hasText("npm run migrate -- --env staging"), 10_000)
        screen.waitForIdle()
        fun top(node: SemanticsMatcher) = screen.onNode(node).fetchSemanticsNode().positionInRoot.y
        assertTrue("the message is above the card", top(why) > top(card))
    }

    @Test
    fun whatComesLaterGoesBelowARefusedMessage() = typing(emptyList()) { it, core ->
        send("refuse this")
        refusalIsInView()
        it.onActivity { core.add("studio", "claude", What.Wrote("The next answer.", false)) }
        val answer = hasText("The next answer.")
        screen.waitUntilAtLeastOneExists(answer, 10_000)
        screen.waitForIdle()
        fun top(node: SemanticsMatcher) = screen.onNode(node).fetchSemanticsNode().positionInRoot.y
        assertTrue("the answer is above the message", top(answer) > top(why))

        // Sent again, it is the newest.
        screen.onNode(hasText("Send again")).assertIsDisplayed().performClick()
        screen.waitUntilDoesNotExist(why, 10_000)
        refusalIsInView()
        assertTrue("the message is above the answer", top(why) > top(answer))
        screen.onNode(hasText("Delete")).performClick()
        screen.waitUntilDoesNotExist(why, 10_000)
    }

    @Test
    fun aMessageUnderWayWhenTheCardComesIsInViewOnceItIsRefused() = refusedAfterTheCard(waits = false)

    @Test
    fun aMessageThatWaitsWhenTheCardComesIsInViewOnceItIsRefused() = refusedAfterTheCard(waits = true)

    private fun refusedAfterTheCard(waits: Boolean) = typing(emptyList()) { it, core ->
        core.waits = waits
        core.refuses = CompletableDeferred()
        send("refuse this too")
        screen.waitUntilAtLeastOneExists(hasText("refuse this too"), 10_000)
        it.onActivity { core.asks(listOf(FakeData.plan())) }
        screen.waitUntilAtLeastOneExists(card, 10_000)
        screen.waitForIdle()
        core.refuses.complete(Unit)
        refusalIsInView()
    }
}
