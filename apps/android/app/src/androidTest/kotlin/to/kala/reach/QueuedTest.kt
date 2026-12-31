// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performScrollToNode
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_wire.Answer
import uniffi.kr_wire.Ask

/** Who writes into the message field what the agent asked on its card is told what their message waits for. */
@OptIn(ExperimentalTestApi::class)
class QueuedTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun aMessageThatWaitsSaysWhatFor() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            fun asks(vararg asks: Ask) = it.onActivity { (app.model(null).core as FakeCore).asks(asks.toList()) }
            // A tall card can leave the message no room on the screen.
            fun says(words: String) = screen.waitUntil("it doesn't say: $words", 10_000) {
                runCatching { screen.onNode(hasTestTag("conversation")).performScrollToNode(hasText(words)) }.isSuccess
            }
            fun Ask.of(session: String) = copy(id = "queued-${System.nanoTime()}", session = session)

            asks()
            it.onActivity { app.model(null).go(Go.Open(SessionRef("studio", "codex"))) }
            try {
                says("Queued")
                asks(FakeData.four().of("codex"))
                says("Waits until you answer the question")
                asks(FakeData.plan().of("codex"))
                says("Waits until you allow or deny")
                // A key can be pressed in Terminal too, and what another agent asks holds nothing up here.
                asks(FakeData.menu(1, 1uL).of("codex"), FakeData.plan().of("claude"))
                says("Queued")
                asks(FakeData.plan().of("codex"))
                says("Waits until you allow or deny")
                // The answer is on its way, and then hasn't got through.
                val core = app.model(null).core as FakeCore
                it.onActivity { core.outOfReach() }
                asks(FakeData.plan().of("codex"))
                says("Waits until you allow or deny")
                it.onActivity { app.model(null).run { answer(openAsks.single(), Answer.Deny(null)) } }
                says("Queued")
                core.givesUp.complete(Unit)
                says("Waits until you allow or deny")
                it.onActivity { core.inReach() }
                asks()
                says("Queued")
            } finally {
                asks()
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }
}
