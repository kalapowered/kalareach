// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The licences of the app and of what it is built from. The text is written by
// scripts/android-notices.py and ships with the app.

package to.kala.reach.ui.settings

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go

@Composable
fun LicencesScreen(model: AppModel) {
    val p = kala
    val context = LocalContext.current
    // In pieces, so that a long text scrolls without being laid out whole.
    val parts by produceState(emptyList<String>()) {
        value = withContext(Dispatchers.IO) {
            // Written when the app is built for release; a build without it still shows the font's licence.
            val text = runCatching { context.assets.open("notices.txt").bufferedReader().use { it.readText() } }
                .getOrElse { context.resources.openRawResource(R.raw.jetbrains_mono_ofl).bufferedReader().use { it.readText() } }
            text.split("\n\n")
        }
    }
    Column(Modifier.fillMaxSize().background(p.ground).statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.fillMaxWidth().padding(horizontal = Space.xxs), verticalAlignment = Alignment.CenterVertically) {
            IconAction(Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.back), { model.go(Go.Back) })
            Text(stringResource(R.string.licences), Modifier.semantics { heading() }, style = Type.bodyStrong)
        }
        SelectionContainer {
            LazyColumn(Modifier.fillMaxSize()) {
                items(parts) {
                    Text(
                        it, Modifier.fillMaxWidth().padding(horizontal = Space.page, vertical = Space.xxs),
                        style = Type.monoSmall, color = p.inkSecond,
                    )
                }
            }
        }
    }
}
