// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The small marks that say a session's state: the leaf of an open door for "needs you", a turning
// ring for work, a tick, a cross, a hollow circle and a moon.

package to.kala.reach.design

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Bedtime
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.dp

enum class Signal { NeedsYou, Working, Finished, Failed, Idle, Offline }

@Composable
fun SignalMark(signal: Signal, label: String?, modifier: Modifier = Modifier) {
    val p = kala
    // The drawn marks say their state too, so that TalkBack hears what the eye sees.
    val said = if (label.isNullOrEmpty()) modifier else modifier.semantics { contentDescription = label }
    when (signal) {
        Signal.NeedsYou -> Leaf(said)
        Signal.Working -> {
            val still = LocalReducedMotion.current
            val turn by rememberInfiniteTransition(label = "ring").animateFloat(
                0f, 360f, infiniteRepeatable(tween(900, easing = LinearEasing), RepeatMode.Restart), label = "turn")
            Canvas(said.size(13.dp)) {
                drawArc(
                    color = p.sageText, startAngle = if (still) -90f else turn - 90f, sweepAngle = 260f,
                    useCenter = false, style = Stroke(1.8.dp.toPx(), cap = StrokeCap.Round))
            }
        }
        Signal.Finished -> Icon(Icons.Rounded.Check, label, modifier.size(16.dp), tint = p.ok)
        Signal.Failed -> Icon(Icons.Rounded.Close, label, modifier.size(16.dp), tint = p.danger)
        Signal.Idle -> Canvas(said.size(9.dp)) { drawCircle(p.inkThird, style = Stroke(1.5.dp.toPx())) }
        Signal.Offline -> Icon(Icons.Rounded.Bedtime, label, modifier.size(14.dp), tint = p.inkThird)
    }
}

/** The open door's leaf, 6 by 19. */
@Composable
fun Leaf(modifier: Modifier = Modifier) {
    val color = kala.amberLeaf
    Canvas(modifier.size(6.dp, 19.dp)) { drawPath(leafPath(size), color) }
}

private fun leafPath(size: Size) = Path().apply {
    moveTo(0f, 0f)
    lineTo(size.width, size.height * 0.14f)
    lineTo(size.width, size.height * 0.86f)
    lineTo(0f, size.height)
    close()
}

/** The light that falls from the leaf onto the floor under it. */
@Composable
fun Beam(modifier: Modifier = Modifier) {
    val p = kala
    Canvas(modifier.width(32.dp)) {
        val mid = size.width / 2
        val top = size.width * 0.09f
        val path = Path().apply {
            moveTo(mid - top, 0f)
            lineTo(mid + top, 0f)
            lineTo(size.width, size.height)
            lineTo(0f, size.height)
            close()
        }
        drawPath(
            path,
            Brush.verticalGradient(
                listOf(p.amber.copy(alpha = p.beamAlpha), p.amber.copy(alpha = 0f)),
                startY = 0f, endY = size.height),
        )
    }
}

/** The warm wash behind a row or card that waits for an answer. */
@Composable
fun washBrush(): Brush {
    val p = kala
    return Brush.horizontalGradient(
        listOf(p.amber.copy(alpha = p.washAlpha * 1.6f), p.amber.copy(alpha = p.washAlpha * 0.4f)),
        startX = 0f, endX = Float.POSITIVE_INFINITY, tileMode = androidx.compose.ui.graphics.TileMode.Clamp)
}

/** The light that falls into a sheet from the top when something waits. */
@Composable
fun sheetWash(): Brush {
    val p = kala
    val reach = with(LocalDensity.current) { 180.dp.toPx() }
    return Brush.verticalGradient(listOf(p.amber.copy(alpha = p.washAlpha * 2), Color.Transparent), endY = reach)
}
