// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextReplacement
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import to.kala.reach.design.KalaTheme
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.AppModel
import to.kala.reach.model.NewSession
import to.kala.reach.model.Prefs
import to.kala.reach.ui.home.NewSessionSheet
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.Trouble

/** A start that the computer refuses. */
@OptIn(ExperimentalTestApi::class)
class NewSessionTest {
    @get:Rule val screen = createComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    @After
    fun end() = scope.cancel()

    @Test
    fun aRefusedStartKeepsTheSheetAndWhatIsInIt() {
        val refusal = "There is no folder ~/no/such on Studio Mac."
        val model = mutableStateOf<AppModel?>(null)
        screen.runOnUiThread {
            val core = object : CoreInterface by FakeCore(app, "quiet") {
                override suspend fun start(machine: String, app: String?, folder: String?, window: Boolean): String =
                    throw Trouble.Here(refusal)
            }
            model.value = AppModel(app, core, Prefs(app), scope).apply { newSession = NewSession("studio") }
        }
        screen.setContent {
            KalaTheme { model.value?.let { model -> model.newSession?.let { NewSessionSheet(model, it) } } }
        }
        screen.waitUntilAtLeastOneExists(hasText("Another folder"), 10_000)
        screen.onNode(hasText("Another folder")).performScrollTo().performClick()
        screen.onNode(hasTestTag("folder")).performTextReplacement("~/no/such")
        screen.onNode(hasTestTag("start")).performClick()

        screen.waitUntilAtLeastOneExists(hasText(refusal), 10_000)
        screen.waitUntilAtLeastOneExists(hasTestTag("folder") and hasText("~/no/such"), 5_000)
        assertNull("it is said twice", model.value!!.problem)

        // What was said is about that folder.
        screen.onNode(hasTestTag("folder")).performTextReplacement("~/work")
        screen.waitForIdle()
        screen.onAllNodes(hasText(refusal)).assertCountEquals(0)
    }
}
