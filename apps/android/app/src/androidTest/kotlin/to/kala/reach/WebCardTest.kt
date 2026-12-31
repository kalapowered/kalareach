// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Intent
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.waitUntilDoesNotExist
import androidx.compose.ui.test.waitUntilExactlyOneExists
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import uniffi.kr_wire.What

/** The card of a web app opens the page that its address names, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class WebCardTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    /** The made-up computer serves its page on a port of its own, which the web view says once it is there. */
    private fun page() = screen.onNode(hasTestTag("address")).fetchSemanticsNode().config[SemanticsProperties.Text]
        .single().text.removePrefix("localhost:").trimStart { it.isDigit() }

    @Test
    fun aCardOpensItsOwnPage() {
        Prefs(app).askedNotifications = true
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            val model = app.model(null)
            val core = model.core as FakeCore
            val ref = SessionRef("studio", runBlocking(Dispatchers.Main) { core.start("studio", "claude", null, false) })
            try {
                val cards = listOf(
                    "http://localhost:8123/tides.html?day=2#noon" to "/tides.html",
                    "http://localhost:8123" to "",
                    // From another computer or a later one: its port is still known.
                    "" to "",
                    "somewhere" to "",
                )
                it.onActivity { core.conversation(ref.machine, ref.session, emptyList()); model.go(Go.Open(ref)) }
                for ((n, card) in cards.withIndex()) {
                    val (url, path) = card
                    it.onActivity { core.comes("studio", ref.session, listOf(FakeData.item(1, What.Link(url, 8123u, "Page $n", true)))) }
                    screen.waitUntilExactlyOneExists(hasText("Page $n"), 10_000)
                    screen.onNode(hasText(app.getString(R.string.open))).performClick()
                    screen.waitUntilExactlyOneExists(hasTestTag("address"), 10_000)
                    assertEquals(url, path, page())
                    it.onActivity { model.go(Go.Back) }
                    screen.waitUntilDoesNotExist(hasTestTag("address"), 10_000)
                }
            } finally {
                it.onActivity { model.go(Go.Home) }
                runBlocking(Dispatchers.Main) { core.close(ref.machine, ref.session) }
            }
        }
    }
}
