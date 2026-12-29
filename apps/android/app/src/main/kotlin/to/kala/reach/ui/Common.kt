// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Small things that several screens use.

package to.kala.reach.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import kotlinx.coroutines.delay
import to.kala.reach.R
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel

/** The time now, moving on every [step] milliseconds, so that "waiting 40 s" counts. */
@Composable
fun rememberNow(step: Long = 1_000): Long {
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(step) {
        while (true) {
            now = System.currentTimeMillis()
            delay(step)
        }
    }
    return now
}

/** A short message above the bar. It goes by itself. */
@Composable
fun ProblemLine(model: AppModel, modifier: Modifier = Modifier) {
    val problem = model.problem ?: return
    LaunchedEffect(problem) {
        delay(6_000)
        model.problem = null
    }
    val p = kala
    Row(
        modifier
            .fillMaxWidth()
            .padding(horizontal = Space.m, vertical = Space.xxs)
            .clip(RoundedCornerShape(Radius.card))
            .background(p.fillStrong)
            .padding(start = Space.m, end = Space.xxs)
            .semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.weight(1f).padding(vertical = Space.s)) { Text(problem, style = Type.secondary, color = p.ink) }
        TextAction(stringResource(R.string.ok), { model.problem = null })
    }
}

/** Ask once before something that can't be taken back. */
@Composable
fun Confirm(title: String, body: String?, action: String, onDismiss: () -> Unit, onAction: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = body?.let { { Text(it) } },
        confirmButton = {
            TextAction(action, { onDismiss(); onAction() }, color = kala.danger)
        },
        dismissButton = { TextAction(stringResource(R.string.cancel), onDismiss) },
    )
}
