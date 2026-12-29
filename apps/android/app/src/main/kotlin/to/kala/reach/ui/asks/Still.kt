// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A button that grants or denies counts only for a finger that came down after its card had stood
// still for a moment: not for a tap that was already on its way when the card rose under it, and not
// for the second of two taps, which lands on the next card.

package to.kala.reach.ui.asks

import android.os.SystemClock
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.changedToDownIgnoreConsumed
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow

private const val SETTLE_MS = 400L

class Still(private val now: () -> Long = SystemClock::uptimeMillis) {
    private var place: Offset? = null
    private var since = now()
    private var down = 0L

    /** Where the buttons are now. A move starts the wait again. */
    fun lies(at: Offset) {
        if (at == place) return
        place = at
        since = now()
    }

    fun pressed(at: Long) {
        down = at
    }

    /** Whether the tap that has just ended counts. One from an assistive tool has no finger. */
    fun counts(): Boolean {
        val at = if (down > 0) down else now()
        down = 0
        return at - since >= SETTLE_MS
    }
}

fun Modifier.watched(still: Still): Modifier = this
    .onGloballyPositioned { still.lies(it.positionInWindow()) }
    .pointerInput(still) {
        awaitPointerEventScope {
            while (true) {
                val event = awaitPointerEvent(PointerEventPass.Initial)
                event.changes.firstOrNull { it.changedToDownIgnoreConsumed() }?.let { still.pressed(it.uptimeMillis) }
            }
        }
    }
