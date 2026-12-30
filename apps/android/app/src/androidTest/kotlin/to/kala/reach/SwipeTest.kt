// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.KalaTheme
import to.kala.reach.ui.home.Swipeable

/** A session's row, swiped away while the list it is in keeps changing. */
@OptIn(ExperimentalTestApi::class)
class SwipeTest {
    @get:Rule val screen = createComposeRule()

    @Test
    fun oneSwipeEndsASessionOnce() {
        var ended = 0
        var news by mutableIntStateOf(0)
        screen.setContent {
            KalaTheme {
                val now = news
                // A new one each time, as each news of the list makes it.
                Swipeable({ ended += 1 + now * 0 }) { Text("shell", Modifier.fillMaxWidth().padding(24.dp)) }
            }
        }
        screen.mainClock.autoAdvance = false
        screen.onNodeWithText("shell").performTouchInput { swipeLeft() }
        repeat(60) {
            news++
            screen.mainClock.advanceTimeByFrame()
        }
        screen.mainClock.autoAdvance = true
        screen.waitForIdle()
        assertEquals(1, ended)
    }
}
