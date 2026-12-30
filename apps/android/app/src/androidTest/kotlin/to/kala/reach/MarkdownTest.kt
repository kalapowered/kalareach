// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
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
    fun aTableInACardBreaksNoWordOfTheLargestText() {
        screen.setContent {
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale = 2f)) {
                Box(Modifier.width(340.dp)) {
                    Markdown("|Table|Before|After|Rows|\n|-|-|-|-|\n|prices|price in cents|price and currency|41,208|", whole = true) {}
                }
            }
        }
        for (cell in listOf("Table", "Before", "After", "Rows", "prices", "price in cents", "price and currency", "41,208")) {
            val laid = mutableListOf<TextLayoutResult>()
            screen.onNodeWithText(cell).performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(laid) }
            val lines = laid.single().let { text -> List(text.lineCount) { cell.substring(text.getLineStart(it), text.getLineEnd(it)).trim() } }
            assertEquals(cell, lines.joinToString(" "))
        }
    }
}
