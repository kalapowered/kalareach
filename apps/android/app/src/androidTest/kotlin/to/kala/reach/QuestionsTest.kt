// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import android.os.SystemClock
import androidx.compose.foundation.text.input.clearText
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isFocused
import androidx.compose.ui.test.isNotFocused
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.waitUntilDoesNotExist
import androidx.compose.ui.test.waitUntilExactlyOneExists
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import java.io.File
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_wire.Ask
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.Question

/** Several questions at once, answered from the top with taps on what is in view. */
@OptIn(ExperimentalTestApi::class)
class QuestionsTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    private val one = FakeData.four().let { four ->
        val asked = four.what as AskWhat.Question
        four.copy(what = asked.copy(questions = asked.questions.take(1).map { it.copy(free = true) }))
    }

    /** Whether the keyboard is up. */
    private var keyboard = { false }

    @Test
    fun oneAfterTheOtherInTheSheet() = answered("needs-you")

    @Test
    fun oneAfterTheOtherOnTheCardOfTheSession() = answered("ask-card")

    @Test
    fun whoWritesInTheSheetReachesTheButton() = withKeyboard { written("needs-you") }

    @Test
    fun whoWritesOnTheCardOfTheSessionReachesTheButton() = withKeyboard { written("ask-card") }

    /** Without a keyboard on the screen nothing closes that would take the focus from the field. */
    @Test
    fun aRealKeyboardWritesNoMoreIntoTheAnswerBefore() = asked("ask-card") { questions ->
        val before = shell("settings get secure show_ime_with_hard_keyboard")
        shell("settings put secure show_ime_with_hard_keyboard 0")
        try {
            val field = inside("ask-card", hasTestTag("free-${questions.first().id}"))
            finger(field)
            screen.waitUntilExactlyOneExists(field and isFocused(), 10_000)
            screen.onNode(field).performTextInput("mine")
            finger(inside("ask-card", hasTestTag("send-answer") and hasText(app.getString(R.string.next_question))))
            screen.waitUntilExactlyOneExists(field and hasText("mine") and isNotFocused(), 10_000)
            until(inside("ask-card", hasText(questions[1].text)))
        } finally {
            shell("settings put secure show_ime_with_hard_keyboard $before")
        }
    }

    /** There the room above the keyboard is no higher than a few lines. */
    @Test
    fun whoWritesOnTheCardOfAPhoneHeldSidewaysSeesTheField() =
        field(one, "wm user-rotation lock 1", "wm user-rotation free")

    /** There the question alone is as high as the room above the keyboard. */
    @Test
    fun whoWritesOnTheCardWithTheLargestTextSeesTheField() {
        val asked = one.what as AskWhat.Question
        val words = "Should the carts be kept in the database that the shop has already, or in a second service that has to be run and watched beside it?"
        val long = one.copy(what = asked.copy(questions = asked.questions.map { it.copy(text = words) }))
        field(long, "settings put system font_scale 2.0", "settings put system font_scale 1.0")
    }

    /** What is written on a card is in view, with the button, on a phone that has been [set] so. */
    private fun field(ask: Ask, set: String, back: String) = withKeyboard {
        shown("ask-card", ask) {
            shell(set)
            try {
                val question = (ask.what as AskWhat.Question).questions.single()
                val field = inside("ask-card", hasTestTag("free-${question.id}"))
                screen.waitUntilExactlyOneExists(field, 10_000)
                finger(field)
                screen.waitUntil("the keyboard didn't come up", 10_000) { keyboard() }
                until(field)
                screen.onNode(field).performTextInput("mine")
                until(field and hasText("mine"))
                until(inside("ask-card", hasTestTag("send-answer") and hasText(app.getString(R.string.send_answer))))
            } finally {
                shell(back)
            }
        }
    }

    /** The bar gives its room to the card for as long as somebody writes there. */
    @Test
    fun whatStandsInTheMessageBarOutlastsAnAnswerOnACard() = withKeyboard {
        asked("ask-card") { questions ->
            val store = app.model(null).conversation(SessionRef("studio", "claude"))
            val bar = hasTestTag("bar")
            val draft = bar and hasText("half a thought", substring = true)
            val file = hasContentDescription(app.getString(R.string.remove_named, "notes.txt"))
            try {
                screen.waitUntilExactlyOneExists(bar, 10_000)
                screen.onNode(bar).performTextInput("half a thought")
                screen.runOnUiThread {
                    // What is taken off the bar goes with its folder.
                    val dir = File(app.cacheDir, "outgoing/${System.nanoTime()}").apply { mkdirs() }
                    store.attach("notes.txt", "") { File(dir, "notes.txt").apply { writeText("notes") } }
                }
                screen.waitUntilExactlyOneExists(file, 10_000)
                val field = inside("ask-card", hasTestTag("free-${questions.first().id}"))
                finger(field)
                screen.waitUntilDoesNotExist(bar, 10_000)
                screen.onNode(field).performTextInput("mine")
                shell("input keyevent KEYCODE_BACK")
                screen.waitUntilExactlyOneExists(draft, 10_000)
                screen.waitUntilExactlyOneExists(file, 10_000)
                // Or the keyboard would come up again by itself.
                screen.waitUntilExactlyOneExists(field and hasText("mine") and isNotFocused(), 10_000)
                answer("ask-card", questions.drop(1))
                screen.onNode(draft).assertExists()
                screen.onNode(file).assertExists()
            } finally {
                screen.runOnUiThread {
                    store.words.clearText()
                    store.files.toList().forEach { store.remove(it.key) }
                }
            }
        }
    }

    @Test
    fun whoSaysWhatToDoInsteadInTheSheetReachesSend() = withKeyboard { said("needs-you") }

    @Test
    fun whoSaysWhatToDoInsteadOnTheCardReachesSend() = withKeyboard { said("ask-card") }

    /** The other field that a card has: what a program is to do instead of what it asked to do. */
    private fun said(place: String) = shown(place, FakeData.change(false)) { ask ->
        val model = app.model(null)
        screen.runOnUiThread { model.work(model.openAsks.first { it.ask.id == ask.id }).say = "" }
        val send = inside(place, hasTestTag("say-send"))
        until(send)
        val field = inside(place, hasTestTag("say"))
        finger(field)
        screen.waitUntil("the keyboard didn't come up", 10_000) { keyboard() }
        for (lines in listOf(1, 4, 8)) {
            screen.onNode(field).performTextReplacement(List(lines) { "line $it" }.joinToString("\n"))
            until(send)
        }
    }

    private fun answered(place: String) = asked(place) { answer(place, it) }

    private fun answer(place: String, questions: List<Question>) {
        val button = inside(place, hasTestTag("send-answer"))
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
    }

    /** With the keyboard up, and an answer that is longer than the room above it. */
    private fun written(place: String) = asked(place) { questions ->
        val field = inside(place, hasTestTag("free-${questions.first().id}"))
        until(field)
        screen.onNode(field).performTouchInput { click() }
        screen.waitUntil("the keyboard didn't come up", 10_000) { keyboard() }
        screen.onNode(field).performTextInput(List(8) { "line $it" }.joinToString("\n"))
        val next = inside(place, hasTestTag("send-answer") and hasText(app.getString(R.string.next_question)))
        until(next)
        finger(next)
        until(inside(place, hasText(questions[1].text)))
        until(inside(place, hasText(questions[1].choices.first().name)))
        // What is typed now would go into the first answer.
        screen.waitUntil("the keyboard is still up", 10_000) { !keyboard() }
    }

    private fun asked(place: String, block: (List<Question>) -> Unit) =
        shown(place, FakeData.four()) { block((it.what as AskWhat.Question).questions) }

    private fun shown(place: String, what: Ask, block: (Ask) -> Unit) {
        Prefs(app).askedNotifications = true
        // What has been answered doesn't come up again.
        val ask = what.copy(id = "$place-${System.nanoTime()}")
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            keyboard = {
                var up = false
                it.onActivity { open ->
                    up = ViewCompat.getRootWindowInsets(open.window.decorView)?.isVisible(WindowInsetsCompat.Type.ime()) == true
                }
                up
            }
            it.onActivity {
                if (place == "ask-card") app.model(null).go(Go.Open(SessionRef("studio", "claude")))
                core = (app.model(null).core as FakeCore).apply { asks(listOf(ask)) }
            }
            try {
                block(ask)
            } finally {
                it.onActivity {
                    core.asks(emptyList())
                    app.model(null).go(Go.Home)
                }
            }
        }
    }

    /** After a made-up tap Android still moves the focus as for a keyboard, and the list with it. */
    private fun finger(what: SemanticsMatcher) {
        fun place() = screen.onNode(what).fetchSemanticsNode().boundsInWindow.center
        // The keyboard may still be on its way and move it.
        var at = place()
        screen.waitUntil("it never came to rest", 10_000) {
            SystemClock.sleep(500)
            // And out of view.
            if (!inView(what)) screen.onNode(what).performScrollTo()
            val before = at
            at = place()
            at == before && inView(what)
        }
        shell("input tap ${at.x.toInt()} ${at.y.toInt()}")
    }

    private fun inside(place: String, what: SemanticsMatcher) = hasAnyAncestor(hasTestTag(place)) and what

    /** Whether a finger finds it: more than half of it is there, and not cut off by what it scrolls in. */
    private fun inView(what: SemanticsMatcher): Boolean {
        val node = screen.onAllNodes(what).fetchSemanticsNodes().singleOrNull() ?: return false
        return node.boundsInRoot.height > node.size.height / 2
    }

    private fun until(there: SemanticsMatcher) = screen.waitUntil(10_000) { inView(there) }
}
