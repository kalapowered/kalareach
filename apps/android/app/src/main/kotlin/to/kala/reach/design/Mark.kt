// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The mark and the wordmark, and the door that opens on the first screen.

package to.kala.reach.design

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.brand.Brand

@Composable
fun Wordmark(modifier: Modifier = Modifier, size: TextUnit = 19.sp, mark: Boolean = true) {
    val p = kala
    val name = Brand.WORD_START + Brand.WORD_END
    Row(
        modifier.clearAndSetSemantics { contentDescription = name },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(Space.xs),
    ) {
        if (mark) Image(painterResource(R.drawable.mark), null, Modifier.size(18.dp, 20.dp))
        Text(
            buildAnnotatedString {
                withStyle(SpanStyle(color = p.ink)) { append(Brand.WORD_START) }
                withStyle(SpanStyle(color = p.sageText)) { append(Brand.WORD_END) }
            },
            fontFamily = KalaFont,
            fontSize = size,
        )
    }
}

/** The door opens, the chevron arrives, and light falls on the floor. */
@Composable
fun DoorScene(modifier: Modifier = Modifier) {
    // The scene in the mark's own units: the mark is 1688 by 1862, the light reaches beyond it.
    val sceneX = -1358f
    val sceneY = -170f
    val sceneW = 4404f
    val sceneH = 2979f
    val still = LocalReducedMotion.current
    val frame = remember { Animatable(if (still) 1f else 0f) }
    val leaf = remember { Animatable(if (still) 1f else 0f) }
    val chevron = remember { Animatable(if (still) 0f else 220f) }
    val arrive = remember { Animatable(if (still) 1f else 0f) }
    val light = remember { Animatable(if (still) 1f else 0f) }
    LaunchedEffect(Unit) {
        launch { frame.animateTo(1f, tween(360, easing = Motion.out)) }
        launch { leaf.animateTo(1f, tween(900, delayMillis = 220, easing = Motion.push)) }
        launch { chevron.animateTo(0f, tween(700, delayMillis = 520, easing = Motion.push)) }
        launch { arrive.animateTo(1f, tween(500, delayMillis = 520, easing = Motion.out)) }
        launch { light.animateTo(1f, tween(1200, delayMillis = 420, easing = Motion.out)) }
    }
    val p = kala
    BoxWithConstraints(modifier.aspectRatio(sceneW / sceneH).clearAndSetSemantics {}) {
        val unit = maxWidth / sceneW
        Canvas(Modifier.fillMaxSize()) {
            val u = size.width / sceneW
            fun at(x: Float, y: Float) = Offset((x - sceneX) * u, (y - sceneY) * u)
            val path = Path().apply {
                val a = at(250f, 1570f)
                moveTo(a.x, a.y)
                listOf(at(818f, 1462f), at(2480f, 2800f), at(-350f, 2800f)).forEach { lineTo(it.x, it.y) }
                close()
            }
            drawPath(
                path,
                Brush.verticalGradient(
                    listOf(p.amber.copy(alpha = p.beamAlpha * light.value), p.amber.copy(alpha = 0f)),
                    startY = at(0f, 1460f).y, endY = at(0f, 2800f).y),
            )
        }
        val mark = Modifier
            .offset(unit * -sceneX, unit * -sceneY)
            .size(unit * 1688f, unit * 1862f)
        Image(painterResource(R.drawable.mark_frame), null, mark.graphicsLayer { alpha = frame.value })
        Image(
            painterResource(R.drawable.mark_leaf), null,
            mark.graphicsLayer {
                transformOrigin = TransformOrigin(818f / 1688f, 0.5f)
                scaleX = leaf.value
                alpha = if (leaf.value > 0f) 1f else 0f
            },
        )
        Image(
            painterResource(R.drawable.mark_chevron), null,
            mark.graphicsLayer {
                translationX = chevron.value / 1688f * size.width
                alpha = arrive.value
            },
        )
    }
}
