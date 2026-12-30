// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextClearance
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Rule
import org.junit.Test

/** What other apps copy: words and links are pasted as they read, and only a file is attached. */
@OptIn(ExperimentalTestApi::class)
class PasteTest {
    @get:Rule val screen = createEmptyComposeRule()

    @Test
    fun wordsAndLinksArePastedAsWords() {
        val app = ApplicationProvider.getApplicationContext<Context>()
        val file = Uri.parse("content://com.example.documents/copied/1")
        val rich = ClipDescription("a document", arrayOf("text/plain", "text/html", "application/x-document"))
        val page = Uri.parse("https://example.com/terms?of=2026#top")
        val clips = listOf(
            ClipData.newPlainText("url", "https://example.com/terms") to "https://example.com/terms",
            ClipData.newHtmlText("page", "npm ERR! missing script", "<p>npm ERR! <b>missing</b> script</p>") to "npm ERR! missing script",
            // As an editor of documents copies its own text: the words, and where it keeps the rest.
            ClipData(rich, ClipData.Item("a paragraph", "<p>a paragraph</p>", null, file)) to "a paragraph",
            ClipData.newRawUri("link", page) to page.toString(),
        )
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use { shown ->
            screen.waitUntilAtLeastOneExists(hasText("Codex"), 10_000)
            screen.onNode(hasText("Codex")).performClick()
            screen.waitUntilExactlyOneExists(hasTestTag("bar"), 10_000)
            val bar = screen.onNode(hasTestTag("bar"))
            fun paste(clip: ClipData) {
                shown.onActivity { it.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip) }
                bar.performClick()
                bar.performSemanticsAction(SemanticsActions.PasteText)
            }
            for ((clip, words) in clips) {
                paste(clip)
                screen.waitUntilExactlyOneExists(hasTestTag("bar") and hasText(words), 5_000)
                screen.waitUntilDoesNotExist(hasContentDescription("Remove", substring = true), 1_000)
                bar.performTextClearance()
            }
            paste(ClipData.newRawUri("picture", file))
            screen.waitUntilExactlyOneExists(hasContentDescription("Remove", substring = true), 5_000)
            bar.assertTextContains("")
        }
    }
}
