// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.asks

import androidx.compose.ui.geometry.Offset
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StillTest {
    private var time = 1_000L
    private val still = Still { time }

    private fun tap(downAt: Long, upAt: Long = downAt + 80): Boolean {
        still.pressed(downAt)
        time = upAt
        return still.counts()
    }

    @Test
    fun aTapThatBeganBeforeTheCardStoodStillDoesNotCount() {
        still.lies(Offset(0f, 900f))
        assertFalse(tap(1_100))
        // Down too early, however late it lifts.
        assertFalse(tap(1_390, 2_000))
        assertTrue(tap(2_000))
    }

    @Test
    fun aMoveStartsTheWaitAgain() {
        still.lies(Offset(0f, 900f))
        time = 2_000
        still.lies(Offset(0f, 700f))
        assertFalse(tap(2_200))
        assertTrue(tap(2_400))
        // Laid out again in the same place is no move.
        time = 3_000
        still.lies(Offset(0f, 700f))
        assertTrue(tap(3_000))
    }

    @Test
    fun aClickWithoutAFingerCountsOnceTheCardStands() {
        still.lies(Offset.Zero)
        time = 1_200
        assertFalse(still.counts())
        time = 1_400
        assertTrue(still.counts())
    }
}
