// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import android.os.SystemClock
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_wire.AskWhat

/** Several questions at once, answered from the top with taps on what is in view. */
@OptIn(ExperimentalTestApi::class)
class QuestionsTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun oneAfterTheOtherInTheSheet() = answered("needs-you") {}

    @Test
    fun oneAfterTheOtherOnTheCardOfTheSession() = answered("ask-card") {
        app.model(null).go(Go.Open(SessionRef("studio", "claude")))
    }

    private fun answered(place: String, open: () -> Unit) {
        Prefs(app).askedNotifications = true
        // What has been answered doesn't come up again.
        val ask = FakeData.four().copy(id = place)
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity {
                open()
                core = (app.model(null).core as FakeCore).apply { asks(listOf(ask)) }
            }
            try {
                val button = inside(place, hasTestTag("send-answer"))
                val questions = (ask.what as AskWhat.Question).questions
                for (question in questions) {
                    val choice = inside(place, hasText(question.choices.first().name))
                    // Either it is in view, or the button leads to it.
                    val next = button and hasText(app.getString(R.string.next_question))
                    screen.waitUntil("${question.text} neither in view nor offered", 10_000) { inView(choice) || inView(next) }
                    if (!inView(choice)) screen.onNode(next).performTouchInput { click() }
                    until(inside(place, hasText(question.text)))
                    until(choice)
                    screen.onNode(choice).performTouchInput { click() }
                }
                until(button and hasText(app.getString(R.string.send_answer)))
                // It takes no tap just after it has moved, and a made-up finger has another clock.
                SystemClock.sleep(1000)
                screen.onNode(button).performSemanticsAction(SemanticsActions.OnClick)
                screen.waitUntil(10_000) { app.model(null).cards(SessionRef("studio", "claude")).isEmpty() }
            } finally {
                it.onActivity {
                    core.asks(emptyList())
                    app.model(null).go(Go.Home)
                }
            }
        }
    }

    private fun inside(place: String, what: SemanticsMatcher) = hasAnyAncestor(hasTestTag(place)) and what

    /** Whether a finger finds it: more than half of it is there, and not cut off by what it scrolls in. */
    private fun inView(what: SemanticsMatcher): Boolean {
        val node = screen.onAllNodes(what).fetchSemanticsNodes().singleOrNull() ?: return false
        return node.boundsInRoot.height > node.size.height / 2
    }

    private fun until(there: SemanticsMatcher) = screen.waitUntil(10_000) { inView(there) }
}
