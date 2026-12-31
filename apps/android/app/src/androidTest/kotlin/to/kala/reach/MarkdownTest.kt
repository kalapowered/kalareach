// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.ui.session.Markdown

class MarkdownTest {
    @get:Rule val screen = createComposeRule()

    /** As in the agents' own terminals. */
    @Test
    fun aSingleLineBreakStays() {
        screen.setContent { Markdown("Tests: 12 passed\nLint: **clean**\n\n- a point\n  and more\n\n> said\n> and done") {} }
        for (text in listOf("Tests: 12 passed\nLint: clean", "a point\nand more", "said\nand done")) {
            screen.onNodeWithText(text).assertIsDisplayed()
        }
    }

    @Test
    fun aListOfTasksHasBoxes() {
        screen.setContent { Markdown("- [ ] milk\n- [x] bread\n  - [ ] with seeds\n- [ ]\n  butter\n- plain [x] point\n\n1. [ ] eggs") {} }
        screen.onNode(hasText("milk") and hasContentDescription("To do")).assertIsDisplayed()
        // One with a list of its own is read piece by piece.
        screen.onNode(hasText("with seeds") and hasContentDescription("To do")).assertIsDisplayed()
        screen.onNode(hasContentDescription("Done")).assertIsDisplayed()
        screen.onNodeWithText("bread").assertIsDisplayed()
        screen.onNodeWithText("plain [x] point").assertIsDisplayed()
        screen.onNode(hasText("butter") and hasContentDescription("To do")).assertIsDisplayed()
        // The number of a list says something, and stays.
        screen.onNodeWithText("1.").assertIsDisplayed()
        screen.onNodeWithText("[ ] eggs").assertIsDisplayed()
        screen.onAllNodesWithText("[", substring = true).assertCountEquals(2)
    }

    @Test
    fun aTableInACardBreaksNoWordOfTheLargestText() {
        val table = "|Table|Before|After|Total|\n|-|-|-|-|\n|prices|price in cents|price and currency|0.08s|"
        show(table, width = 340.dp, fontScale = 2f)
        listOf("Table", "Before", "After", "Total", "prices", "price in cents", "price and currency", "0.08s").forEach(::unbroken)
    }

    @Test
    fun aTableInACardBreaksNoNameInCode() {
        show("|Function|Calls|Total|\n|-|-|-|\n|`getUserPermissions()`|12,408|0.08s|", width = 290.dp, fontScale = 1f)
        listOf("Function", "getUserPermissions()", "12,408", "0.08s").forEach(::unbroken)
    }

    private fun show(table: String, width: Dp, fontScale: Float) = screen.setContent {
        CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale)) {
            Box(Modifier.width(width)) { Markdown(table, whole = true) {} }
        }
    }

    /** Its lines end between words alone. */
    private fun unbroken(cell: String) {
        val laid = mutableListOf<TextLayoutResult>()
        screen.onNodeWithText(cell).performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(laid) }
        val lines = laid.single().let { text -> List(text.lineCount) { cell.substring(text.getLineStart(it), text.getLineEnd(it)).trim() } }
        assertEquals(cell, lines.joinToString(" "))
    }
}
