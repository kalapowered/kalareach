// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import android.view.View
import android.view.WindowInsets
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.Dark
import to.kala.reach.design.Light
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef

/** A program that takes its terminal for dark chose colours for a dark ground, whatever the phone's look. */
@OptIn(ExperimentalTestApi::class)
class GroundTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun terminalHasTheGroundThatItsProgramBelievesIn() = inTerminal { it, core ->
        for ((dark, ground) in listOf(true to Dark.tty, false to Light.tty)) {
            it.onActivity { core.ground("claude", dark) }
            screen.waitUntil(10_000) { ground() == ground }
        }
    }

    @Test
    fun whatIsTypedWhileTheLookChangesArrives() = inTerminal { it, core ->
        lateinit var page: View
        it.onActivity { a -> page = a.window.decorView }
        fun keyboard() = page.rootWindowInsets.isVisible(WindowInsets.Type.ime())
        screen.onNode(hasTestTag("terminal")).performClick()
        screen.waitUntil("the keyboard is up", 10_000) { keyboard() }
        val words = "whatever is typed"
        for ((at, letter) in words.withIndex()) {
            if (at % 5 == 2) it.onActivity { core.ground("claude", at % 2 == 0) }
            InstrumentationRegistry.getInstrumentation().sendStringSync(letter.toString())
        }
        runCatching { screen.waitUntil(10_000) { core.typed.toString() == words } }
        assertEquals(words, core.typed.toString())
        assertTrue("the keyboard stays", keyboard())
    }

    private fun inTerminal(test: (ActivityScenario<MainActivity>, FakeCore) -> Unit) {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            lateinit var core: FakeCore
            it.onActivity {
                val model = app.model(null)
                core = model.core as FakeCore
                model.go(Go.Open(SessionRef("studio", "claude")))
            }
            try {
                screen.waitUntilAtLeastOneExists(hasText("Terminal"), 10_000)
                screen.onNode(hasText("Terminal")).performClick()
                screen.waitUntilAtLeastOneExists(hasTestTag("terminal"), 10_000)
                test(it, core)
            } finally {
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }

    /** The colour in the last corner, where no text stands. */
    private fun ground(): Color = screen.onNode(hasTestTag("terminal")).captureToImage().toPixelMap().let { it[it.width - 2, it.height - 2] }
}
