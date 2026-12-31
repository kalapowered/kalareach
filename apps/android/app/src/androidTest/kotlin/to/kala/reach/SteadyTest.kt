// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.ui.session.steady

/** What is read while an answer grows below it, in a list like the conversation's: laid out from its end. */
class SteadyTest {
    @get:Rule val screen = createComposeRule()
    private var lines by mutableIntStateOf(100)
    private val list = LazyListState()

    /** The answer, of lines 20 high, under [above] rows from before it. Ten fit. */
    private fun show(above: Int) = screen.setContent {
        LazyColumn(
            Modifier.size(300.dp, 200.dp).testTag("list"), list, PaddingValues(vertical = PADDING.dp),
            reverseLayout = true,
        ) {
            item("working") { Row("working") }
            item("answer") {
                Column(Modifier.steady(list, "answer", following = false, written = true)) { repeat(lines) { Row("line $it") } }
            }
            items(above, key = { it }) { Row("above $it") }
        }
    }

    @Composable
    private fun Row(name: String) = Box(Modifier.fillMaxWidth().height(20.dp).testTag(name))

    private fun top(row: String) = screen.onNodeWithTag(row).getUnclippedBoundsInRoot().top.value

    private fun scroll(row: Int, up: Float = 0f) = screen.runOnIdle {
        runBlocking { list.scrollToItem(row, with(screen.density) { up.dp.roundToPx() }) }
    }

    private fun grow(by: Int) {
        lines += by
        screen.waitForIdle()
    }

    @Test
    fun whatIsReadInAGrowingAnswerStays() {
        show(above = 50)
        scroll(1, up = 500f)
        val before = top("line 70")
        repeat(5) { grow(3) }
        assertEquals(before, top("line 70"), 1f)
    }

    @Test
    fun theStartOfTheFirstAnswerStays() {
        show(above = 0)
        scroll(1, up = 5000f)
        assertEquals(PADDING, top("line 0"), 1f)
        repeat(3) { grow(2) }
        assertEquals(PADDING, top("line 0"), 1f)
    }

    /** Drags on towards the end, in steps that each move [row] by just as much. */
    private fun drag(steps: Int, row: String) = repeat(steps) {
        val before = top(row)
        screen.onNodeWithTag("list").performTouchInput { moveBy(Offset(0f, -10.dp.toPx())) }
        screen.waitForIdle()
        assertEquals(before - 10, top(row), 1f)
    }

    @Test
    fun comingDownIntoAnAnswerThatGrewOutOfViewIsNoJump() {
        show(above = 50)
        scroll(7)
        val list = screen.onNodeWithTag("list")
        list.performTouchInput { down(Offset(100f, height - 10f)) }
        // The first steps are lost before it counts as a drag.
        repeat(3) { list.performTouchInput { moveBy(Offset(0f, -10.dp.toPx())) } }
        // The answer is measured ahead, then lies in the padding below the rows, and grows all the time.
        repeat(17) {
            val row = "above ${9 - it / 2}"
            drag(1, row)
            val before = top(row)
            grow(6)
            assertEquals(before, top(row), 1f)
        }
        list.performTouchInput { up() }
    }

    @Test
    fun whatWasTappedStaysWhileRowsAboveAndBelowItGrow() {
        var above by mutableIntStateOf(2)
        var below by mutableIntStateOf(2)
        screen.setContent {
            LazyColumn(Modifier.size(300.dp, 200.dp), list, reverseLayout = true) {
                fun rows(name: String, lines: () -> Int) = item(name) {
                    Column(Modifier.steady(list, name, following = false, written = false) { "tapped" }) {
                        repeat(lines()) { Row("$name $it") }
                    }
                }
                rows("below") { below }
                rows("tapped") { 1 }
                rows("above") { above }
                items(50, key = { it }) { Row("far $it") }
            }
        }
        val before = top("tapped 0")
        above += 2
        screen.waitForIdle()
        assertEquals(before, top("tapped 0"), 1f)
        below += 3
        screen.waitForIdle()
        assertEquals(before, top("tapped 0"), 1f)
        above += 1
        screen.waitForIdle()
        assertEquals(before, top("tapped 0"), 1f)
    }

    @Test
    fun whatIsOpenedComesIntoViewButItsFirstLineStays() {
        var below by mutableIntStateOf(3)
        var inside by mutableIntStateOf(1)
        screen.setContent {
            LazyColumn(Modifier.size(300.dp, 200.dp), list, reverseLayout = true) {
                if (below > 0) item("below") { Column { repeat(below) { Row("below $it") } } }
                item("tapped") {
                    val steady = Modifier.steady(list, "tapped", following = false, written = false, newest = below == 0) { "tapped" }
                    Column(steady) { repeat(inside) { Row("tapped $it") } }
                }
                items(50, key = { it }) { Row("far $it") }
            }
        }
        assertEquals(120f, top("tapped 0"), 1f)
        // It fits over what stands below it.
        inside = 3
        screen.waitForIdle()
        assertEquals(120f, top("tapped 0"), 1f)
        // Two lines more than there is room for.
        inside = 6
        screen.waitForIdle()
        assertEquals(180f, top("tapped 5"), ROUNDED)
        assertEquals(80f, top("tapped 0"), ROUNDED)
        inside = 40
        screen.waitForIdle()
        assertEquals(0f, top("tapped 0"), 1f)
    }

    @Test
    fun theNewestRowOpensWithTheEndInView() {
        var inside by mutableIntStateOf(1)
        screen.setContent {
            LazyColumn(Modifier.size(300.dp, 200.dp), list, reverseLayout = true) {
                item("line") { Row("line") }
                item("tapped") {
                    val steady = Modifier.steady(list, "tapped", following = false, written = false, newest = true) { "tapped" }
                    Column(steady) { repeat(inside) { Row("tapped $it") } }
                }
                items(50, key = { it }) { Row("far $it") }
            }
        }
        inside = 5
        screen.waitForIdle()
        assertEquals(180f, top("line"), ROUNDED)
        assertEquals(80f, top("tapped 0"), ROUNDED)
        inside = 30
        screen.waitForIdle()
        assertEquals(0f, top("tapped 0"), 1f)
    }

    private companion object {
        const val PADDING = 15f
        /** Each line is a whole number of pixels. */
        const val ROUNDED = 3f
    }
}
