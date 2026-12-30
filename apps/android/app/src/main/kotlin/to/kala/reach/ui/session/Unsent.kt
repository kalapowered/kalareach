// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Words that were typed for a session that can't take them any more: shown, to be copied.

package to.kala.reach.ui.session

import android.content.ClipData
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import to.kala.reach.R
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala

@Composable
fun Unsent(text: String, modifier: Modifier = Modifier) {
    if (text.isBlank()) return
    val p = kala
    Column(modifier.fillMaxWidth().padding(horizontal = Space.page)) {
        Text(stringResource(R.string.typed_not_sent), style = Type.footnote, color = p.inkSecond)
        SelectionContainer {
            Text(
                text,
                Modifier.padding(top = Space.xs).fillMaxWidth().heightIn(max = 160.dp)
                    .clip(RoundedCornerShape(Radius.card)).background(p.fill).verticalScroll(rememberScrollState())
                    .padding(Space.s),
                style = Type.secondary, color = p.ink,
            )
        }
        CopyAction(text)
    }
}

@Composable
fun CopyAction(text: String) {
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    var copied by remember(text) { mutableStateOf(false) }
    TextAction(stringResource(if (copied) R.string.copied else R.string.copy), {
        scope.launch {
            clipboard.setClipEntry(ClipEntry(ClipData.newPlainText("text", text)))
            copied = true
        }
    })
}
