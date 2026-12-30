// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.graphics.Color
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Rule
import org.junit.Test
import to.kala.reach.ui.files.PageView

/** A page that an agent wrote, as the app draws it. */
@OptIn(ExperimentalTestApi::class)
class PageViewTest {
    @get:Rule val screen = createComposeRule()

    /** A web view that isn't told its height has none for the page: nearly every page asks for it. */
    @Test
    fun aPageAsTallAsItsViewIsThatTall() {
        screen.setContent { PageView("<body style='margin:0'><div style='height:100vh;background:#f00'></div>") }
        screen.waitUntil("the page is as tall as its view", 15_000) {
            val shot = InstrumentationRegistry.getInstrumentation().uiAutomation.takeScreenshot()
            shot.getPixel(shot.width / 2, shot.height / 2) == Color.RED
        }
    }
}
