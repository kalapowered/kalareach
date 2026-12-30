// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.Manifest
import android.content.Intent
import android.os.Build
import android.view.KeyEvent
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs

/** Typing a code, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class PairTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val phone = InstrumentationRegistry.getInstrumentation()

    private fun open(block: (ActivityScenario<MainActivity>) -> Unit) {
        if (Build.VERSION.SDK_INT >= 37) {
            phone.uiAutomation.grantRuntimePermission(app.packageName, Manifest.permission.ACCESS_LOCAL_NETWORK)
        }
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            screen.waitUntilAtLeastOneExists(hasText("Studio Mac", substring = true), 10_000)
            block(it)
        }
    }

    /** To whatever has the keyboard, as a person's typing goes. */
    private fun type(words: String) {
        phone.sendStringSync(words)
        screen.waitForIdle()
    }

    private fun press(key: Int) {
        phone.sendKeyDownUpSync(key)
        screen.waitForIdle()
    }

    private val typed
        get() = screen.onNodeWithTag("code").fetchSemanticsNode().config.getOrNull(SemanticsProperties.EditableText)?.text

    @Test
    fun aWrongCodeIsPutRightWhereItStands() = open {
        val wrong = hasText("That code didn’t work", substring = true)
        it.onActivity { app.model(null).go(Go.Pair(scan = false)) }
        try {
            screen.waitUntilAtLeastOneExists(hasTestTag("code"), 10_000)
            screen.waitForIdle()
            type("badXvotk")
            screen.waitUntilAtLeastOneExists(wrong, 10_000)

            press(KeyEvent.KEYCODE_DEL)
            assertEquals("badXvot", typed)
            screen.waitUntilDoesNotExist(wrong, 5_000)
            type("K")
            assertEquals("badXvotK", typed)
            screen.waitUntilAtLeastOneExists(wrong, 10_000)

            // One more than fits is the first of a new code, and the next one goes behind it.
            type("a")
            assertEquals("a", typed)
            press(KeyEvent.KEYCODE_MOVE_HOME)
            type("b")
            assertEquals("ab", typed)
        } finally {
            it.onActivity { app.model(null).go(Go.Home) }
        }
    }
}
