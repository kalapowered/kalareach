// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_wire.Answer
import uniffi.kr_wire.Ask
import uniffi.kr_wire.AskOver
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.QuestionReply

/** An answer that doesn't count, and whose question goes, card and all: the phone still says so. */
@OptIn(ExperimentalTestApi::class)
class TooLateTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    private class Page(val model: AppModel, val core: FakeCore, val open: OpenAsk, val main: (() -> Unit) -> Unit) {
        fun answer() = main {
            val question = (open.ask.what as AskWhat.Question).questions.first()
            model.answer(open, Answer.Replies(listOf(QuestionReply(question.id, listOf(question.choices.first().id), null))))
        }

        /** As the core says it: that the question is over, and then the list without it. */
        fun goes(over: AskOver = AskOver.Gone) = main {
            model.askOver("studio", open.ask.id, over)
            core.asks(emptyList())
        }
    }

    private fun with(what: Ask, block: (Page) -> Unit) {
        Prefs(app).askedNotifications = true
        val ask = what.copy(id = "late-${System.nanoTime()}")
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var model: AppModel
            it.onActivity {
                model = app.model(null)
                model.problem = null
                model.go(Go.Open(SessionRef("studio", "claude")))
                (model.core as FakeCore).asks(listOf(ask))
            }
            val core = model.core as FakeCore
            fun open() = model.openAsks.firstOrNull { open -> open.ask.id == ask.id }
            screen.waitUntil(10_000) { open() != null && model.onScreen?.session == "claude" }
            try {
                block(Page(model, core, open()!!) { work -> it.onActivity { work() } })
            } finally {
                it.onActivity {
                    core.inReach()
                    core.asks(emptyList())
                    model.problem = null
                    model.go(Go.Home)
                }
            }
        }
    }

    private fun says(words: String) = screen.waitUntilAtLeastOneExists(hasText(words), 5_000)

    @Test
    fun theQuestionGoesWhileItsAnswerIsOnItsWay() = with(FakeData.four()) {
        it.answer()
        it.goes()
        says("That was already over, so your answer didn't count.")
    }

    /** The word that it is over and the refusal come on two ways, in either order. */
    @Test
    fun theQuestionGoesRightAfterTheReason() = with(FakeData.four()) {
        it.main { it.core.outOfReach(); it.core.asks(listOf(it.open.ask)) }
        it.answer()
        it.core.givesUp.complete(Unit)
        says(UNREACHED)
        it.goes()
        screen.waitUntil(5_000) { it.model.problem == UNREACHED }
        says(UNREACHED)
    }

    /** The person has read it on the card. */
    @Test
    fun aQuestionThatGoesLaterGoesWithoutAWord() = with(FakeData.four()) {
        it.main { it.core.outOfReach(); it.core.asks(listOf(it.open.ask)) }
        it.answer()
        it.core.givesUp.complete(Unit)
        says(UNREACHED)
        Thread.sleep(3_000)
        it.goes()
        screen.waitUntil(5_000) { it.model.openAsks.isEmpty() }
        Thread.sleep(500)
        assertNull(it.model.problem)
    }

    /** The card says for a moment who it was. */
    @Test
    fun somebodyWasFaster() = with(FakeData.four()) {
        it.answer()
        it.goes(AskOver.Answered("Office", "Friday"))
        says("Office already answered: Friday")
        Thread.sleep(1_000)
        assertNull(it.model.problem)
    }

    @Test
    fun theDialogGoesWhileAKeyIsOnItsWay() = with(FakeData.menu(1, 1uL)) {
        it.main { it.model.press(it.open, "enter", 1uL) }
        it.goes()
        says("That was already over, so your last key did nothing.")
    }

    private companion object {
        const val UNREACHED = "Can't reach Studio Mac. Check that it is on and online."
    }
}
