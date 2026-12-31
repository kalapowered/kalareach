// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.app.ActivityManager
import android.app.ActivityOptions
import android.app.PendingIntent
import android.content.Intent
import android.os.Build
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Rule
import org.junit.Test
import to.kala.reach.model.Go
import to.kala.reach.model.Prefs
import to.kala.reach.push.Notifications

/** A tap on a notification, as the system passes it on. */
internal fun tap(on: PendingIntent) {
    val options = ActivityOptions.makeBasic()
    if (Build.VERSION.SDK_INT >= 36) {
        options.setPendingIntentBackgroundActivityStartMode(ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOW_ALWAYS)
    } else if (Build.VERSION.SDK_INT >= 34) {
        @Suppress("DEPRECATION")
        options.setPendingIntentBackgroundActivityStartMode(ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED)
    }
    on.send(ApplicationProvider.getApplicationContext(), 0, null, null, null, null, options.toBundle())
}

/** What a tap on a notification does to an app that is open, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class DoorTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()

    @Test
    fun theOpenAppStaysAndShowsTheSession() {
        Prefs(app).askedNotifications = true
        val recent = app.getSystemService(ActivityManager::class.java)
        // Android brings back what stood there before the phone was started again.
        recent.appTasks.forEach { it.finishAndRemoveTask() }
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            var before: MainActivity? = null
            it.onActivity { open -> before = open }
            try {
                tap(Notifications.open(app, "studio", "claude"))
                screen.waitUntilAtLeastOneExists(hasTestTag("command-claude/model"), 10_000)
                it.onActivity { open -> assertSame("the app was made anew", before, open) }
                val task = recent.appTasks.single().taskInfo!!
                assertEquals(MainActivity::class.java.name, task.topActivity?.className)
                assertEquals(1, task.numActivities)
            } finally {
                it.onActivity { app.model(null).go(Go.Home) }
            }
        }
    }
}
