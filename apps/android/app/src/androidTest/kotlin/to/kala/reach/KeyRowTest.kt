// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.view.View
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.KalaTheme
import to.kala.reach.ui.terminal.KeyRow
import to.kala.reach.ui.terminal.Modifiers

/** The terminal's keys while the computer goes and comes back. */
class KeyRowTest {
    @get:Rule val screen = createComposeRule()

    private lateinit var page: View

    /** From the keyboard to whatever window has it, as a person's typing goes. A menu keeps it for a moment after it closed. */
    private fun type(words: String) {
        screen.waitUntil("the page has the keyboard", 10_000) { page.hasWindowFocus() }
        InstrumentationRegistry.getInstrumentation().sendStringSync(words)
        screen.waitForIdle()
    }

    @Test
    fun theMenuOfMoreKeysStaysClosedWhenTheComputerIsBack() {
        var live by mutableStateOf(true)
        val typed = TextFieldState()
        screen.setContent {
            page = LocalView.current
            KalaTheme {
                Column {
                    BasicTextField(typed, Modifier.testTag("typed"))
                    KeyRow(
                        remember { Modifiers() }, keyboard = true, live = live,
                        send = {}, key = { _, _ -> }, hold = { it() }, toggleKeyboard = {},
                    )
                }
            }
        }
        screen.onNodeWithTag("typed").performClick()
        screen.onNodeWithText("⋯").performScrollTo().performClick()
        screen.onNodeWithText("Page Up").assertExists()
        // It takes the keyboard a moment after it shows. Closed before that, it would still take it.
        screen.waitUntil("the menu has the keyboard", 10_000) { !page.hasWindowFocus() }

        live = false
        screen.onNodeWithText("Page Up").assertDoesNotExist()
        type("abc")
        // On a busy phone the last letter comes a moment after it was sent.
        screen.waitUntil("abc stands in the field", 10_000) { typed.text.toString() == "abc" }

        live = true
        screen.waitForIdle()
        type("def")
        screen.waitUntil("def stands behind it", 10_000) { typed.text.toString() == "abcdef" }
        screen.onNodeWithText("Page Up").assertDoesNotExist()
    }

    @Test
    fun controlCIsAKeyOfItsOwnAndUsesUpAHeldCtrl() {
        val sent = mutableListOf<List<Byte>>()
        val mods = Modifiers()
        screen.setContent {
            KalaTheme {
                KeyRow(
                    mods, keyboard = true, live = true, send = { sent += it.toList() },
                    key = { _, _ -> }, hold = { it() }, toggleKeyboard = {},
                )
            }
        }
        screen.onNodeWithText("ctrl").performScrollTo().performClick()
        screen.onNodeWithText("^C").performScrollTo().performClick()
        screen.onNodeWithText("/").performScrollTo().performClick()
        assertEquals(listOf(listOf<Byte>(3), listOf('/'.code.toByte())), sent)
    }

    /** The key that is cut at the end fades out there, right beside the keyboard's button. */
    @Test
    fun whatTheFadeHidesTakesNoTap() {
        var pressed = 0
        screen.setContent {
            KalaTheme {
                Box(Modifier.width(250.dp).testTag("keys")) {
                    KeyRow(
                        remember { Modifiers() }, keyboard = true, live = true,
                        send = { pressed++ }, key = { _, _ -> pressed++ }, hold = { pressed++ }, toggleKeyboard = {},
                    )
                }
            }
        }
        val end = screen.onNodeWithTag("keyboard").getUnclippedBoundsInRoot().left
        val keys = screen.onNodeWithTag("keys")
        for (at in listOf(end - 2.dp, end - 6.dp)) keys.performTouchInput { click(Offset(at.toPx(), centerY)) }
        screen.waitForIdle()
        assertEquals(0, pressed)
        keys.performTouchInput { click(Offset((end - 26.dp).toPx(), centerY)) }
        screen.waitForIdle()
        assertEquals(1, pressed)
    }
}
