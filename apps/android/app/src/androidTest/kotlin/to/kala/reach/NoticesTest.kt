// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.Manifest
import android.accessibilityservice.AccessibilityService
import android.app.Notification
import android.app.NotificationManager
import android.content.Intent
import android.os.Build
import android.widget.FrameLayout
import android.widget.TextView
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.launch
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Go
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Prefs
import to.kala.reach.model.SessionRef
import to.kala.reach.push.End
import to.kala.reach.push.Notifications
import to.kala.reach.push.Outcome
import uniffi.kr_core.OpenedNote
import uniffi.kr_wire.Note
import uniffi.kr_wire.NoteChoice
import uniffi.kr_wire.NoteWhat

/** The system's mark on a notification that makes no sound (Notification.FLAG_SILENT, which apps don't see). */
private const val SILENT = 1 shl 17

/** What a push puts up while the app is open, on a made-up computer of the debug build. */
@OptIn(ExperimentalTestApi::class)
class NoticesTest {
    @get:Rule val screen = createEmptyComposeRule()

    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val notices = app.getSystemService(NotificationManager::class.java)

    /** A permission as that computer's push brings it, under a title of its own. Gives its ask, and its push's name. */
    private fun push(machine: String, title: String, session: String = "claude"): Pair<OpenedNote, String> {
        val id = "$title-${System.nanoTime()}"
        val note = Note(machine, session, System.currentTimeMillis().toULong(), title, "Run: make", NoteWhat.Permission(id))
        val opened = OpenedNote(note, "Studio Mac")
        Notifications.shows(app, opened, sealed = id, push = id, loud = true, handed = 0)
        return opened to id
    }

    /** The word that a session of that computer is done. */
    private fun finished(session: String, title: String) {
        done(session, title)
        until { shown(title) != null }
        assertNotNull(shown(title))
    }

    private fun done(session: String, title: String, push: String = "$title-${System.nanoTime()}") {
        val note = Note("studio", session, System.currentTimeMillis().toULong(), title, "All done.", NoteWhat.Finished)
        val sealed = "$title-${System.nanoTime()}"
        Notifications.shows(app, OpenedNote(note, "Studio Mac"), sealed, push, loud = true, handed = 0)
    }

    /** An Allow from the notification, with what became of it. */
    private fun tapped(title: String, end: End, inApp: Boolean = false): String {
        // The system drops what an app changes when it posts more than five times a second.
        Thread.sleep(2_000)
        val (opened, id) = push("studio", title)
        until { shown(title) != null }
        Notifications.outcome(app, id, opened, Outcome(end.name, end, inApp), app.shown)
        until { words(title) == end.name }
        assertEquals(end.name, words(title))
        return id
    }

    private fun words(title: String) = shown(title)?.extras?.getCharSequence(Notification.EXTRA_TEXT)?.toString()

    private fun shown(title: String): Notification? = notices.activeNotifications.map { it.notification }
        .firstOrNull { it.extras.getCharSequence(Notification.EXTRA_TITLE)?.toString() == title }

    private fun until(there: () -> Boolean) {
        val until = System.currentTimeMillis() + 5_000
        while (!there() && System.currentTimeMillis() < until) Thread.sleep(100)
    }

    private fun onPage(session: String) = app.model(null).onScreen?.session == session

    /**
     * Under a test, pages are drawn only while the test waits for them this way. For some seconds after
     * Home, Android may hold back what would come to the front.
     */
    private fun page(there: () -> Boolean) = screen.waitUntil(20_000, there)

    private fun open(block: (ActivityScenario<MainActivity>) -> Unit) {
        if (Build.VERSION.SDK_INT >= 33) {
            InstrumentationRegistry.getInstrumentation().uiAutomation
                .grantRuntimePermission(app.packageName, Manifest.permission.POST_NOTIFICATIONS)
        }
        Prefs(app).apply {
            askedNotifications = true
            notifyNeeds = true
            notifyFinished = true
        }
        notices.cancelAll()
        ActivityScenario.launch<MainActivity>(Intent(app, MainActivity::class.java).putExtra("fake", "held")).use {
            screen.waitUntilAtLeastOneExists(hasText("Studio Mac", substring = true), 10_000)
            screen.waitForIdle()
            block(it)
        }
    }

    /** Android 16, as it first came out, muted every new one that joined others. */
    @Test
    fun whatIsDoneRingsAlsoWhileOthersShow() = open {
        fun rings(session: String) {
            done(session, session, push = session)
            // The system rings after 0.2 seconds. After three it groups, and marks what has rung.
            Thread.sleep(1_000)
            assertEquals(session, 0, shown(session)!!.flags and SILENT)
        }
        for (session in listOf("Claude Code", "Codex", "OpenCode")) rings(session)
        Thread.sleep(4_000)
        // It goes on, and is done once more.
        rings("Claude Code")
    }

    /** Nobody may miss that their answer or their message didn't count. */
    @Test
    fun whatDidNotGetThroughRingsAlsoWhileOthersShow() = open {
        fun rings(title: String) {
            until { shown(title) != null }
            Thread.sleep(1_000)
            assertEquals(title, 0, shown(title)!!.flags and SILENT)
        }
        finished("codex", "Codex finished")
        for (end in listOf(End.REFUSED, End.UNKNOWN)) {
            val (opened, id) = push("studio", "asked, $end")
            rings("asked, $end")
            // As long as a person takes to answer.
            Thread.sleep(3_000)
            Notifications.outcome(app, id, opened, Outcome(end.name, end), inFront = false)
            until { words("asked, $end") == end.name }
            rings("asked, $end")
        }
        val ask = OpenAsk(app.model(null).card("studio")!!.machine, null, FakeData.plan())
        Notifications.notThrough(app, ask, "not through", "Your answer")
        rings("not through")
    }

    @Test
    fun aQuestionThatComesUpInTheAppMakesNoBannerOfItsOwn() = open { scenario ->
        push("studio", "while the app is open")
        until { shown("while the app is open") != null }
        assertEquals(Notification.GROUP_ALERT_SUMMARY, shown("while the app is open")!!.groupAlertBehavior)

        scenario.moveToState(Lifecycle.State.CREATED)
        push("studio", "once it is left")
        until { shown("once it is left") != null }
        assertNotEquals(Notification.GROUP_ALERT_SUMMARY, shown("once it is left")!!.groupAlertBehavior)
        scenario.moveToState(Lifecycle.State.RESUMED)
    }

    @Test
    fun anAnswerThatCountsIsNotSaidOverTheApp() = open { scenario ->
        val (allowed, id) = push("studio", "allowed over the app")
        until { shown("allowed over the app") != null }
        Notifications.outcome(app, id, allowed, Outcome("Allowed", End.SETTLED, inApp = true), app.shown)
        until { shown("allowed over the app") == null }
        assertNull(shown("allowed over the app"))
        tapped("refused over the app", End.REFUSED)
        // The app never had its card, so it can't say who was faster.
        tapped("answered elsewhere over the app", End.SETTLED)

        // The app comes to the front through that very tap.
        scenario.moveToState(Lifecycle.State.CREATED)
        until { !app.shown }
        tapped("allowed before it came", End.SETTLED, inApp = true)
        scenario.moveToState(Lifecycle.State.RESUMED)
        until { shown("allowed before it came") == null }
        assertNull(shown("allowed before it came"))
        assertNotNull(shown("refused over the app"))
    }

    @Test
    fun anAnswerThatWasRefusedStaysWhenItsAskIsOver() = open { scenario ->
        scenario.moveToState(Lifecycle.State.CREATED)
        val refused = tapped("refused", End.REFUSED)
        val unknown = tapped("not confirmed", End.UNKNOWN)
        tapped("answered elsewhere", End.SETTLED)
        for (title in listOf("refused", "not confirmed")) {
            // Without one from us, Android sets an end of its own some days later.
            assertNotEquals(10_000, shown(title)!!.timeoutAfter)
            assertEquals(0, shown(title)!!.flags and Notification.FLAG_ONLY_ALERT_ONCE)
        }
        assertEquals(10_000, shown("answered elsewhere")!!.timeoutAfter)

        // The word that both are over.
        Notifications.answered(app, "studio", refused)
        Notifications.answered(app, "studio", unknown)
        until { shown("not confirmed") == null }
        assertNull(shown("not confirmed"))
        assertNotNull(shown("refused"))
        // The same word as a push, which has the name of the notification.
        val at = System.currentTimeMillis().toULong()
        val over = Note("studio", "claude", at, "Studio Mac", "", NoteWhat.Over(refused))
        Notifications.shows(app, OpenedNote(over, "Studio Mac"), sealed = "over-$refused", push = refused, loud = false, handed = 0)
        Thread.sleep(1_000)
        assertNotNull(shown("refused"))
        scenario.moveToState(Lifecycle.State.RESUMED)
    }

    @Test
    fun aRefusedAskThatShowsSomethingNewIsPutUpAgain() = open { scenario ->
        scenario.moveToState(Lifecycle.State.CREATED)
        val ask = tapped("refused before", End.REFUSED)
        val note = Note(
            "studio", "claude", System.currentTimeMillis().toULong(), "the new question", "Run: make", NoteWhat.Permission(ask),
        )
        Notifications.shows(app, OpenedNote(note, "Studio Mac"), sealed = "$ask-2", push = "$ask-2", loud = true, handed = 0)
        until { shown("the new question") != null }
        assertNotNull(shown("the new question"))
        scenario.moveToState(Lifecycle.State.RESUMED)
    }

    /** Google may bring the word only once somebody has opened the session by hand. */
    @Test
    fun whatIsDoneInTheSessionThatIsLookedAtNeedsNoNotification() = open {
        tap(Notifications.open(app, "studio", "codex"))
        page { Notifications.looked == SessionRef("studio", "codex") }
        done("codex", "done before their eyes")
        finished("claude", "done elsewhere")
        assertNull(shown("done before their eyes"))
    }

    /** What a turn asked at its end stays beside the next word of its session, until the computer takes it away. */
    @Test
    fun aQuestionAtTheEndOfATurnStandsByItselfUntilItIsOver() = open {
        val at = System.currentTimeMillis().toULong()
        fun shows(id: String, note: Note) {
            val loud = note.what == NoteWhat.Finished
            Notifications.shows(app, OpenedNote(note, "Studio Mac"), sealed = "$id-$loud", push = id, loud = loud, handed = 0)
        }
        val asked = Note("studio", "claude", at, "asked at the end", "May the beta start at noon?", NoteWhat.Finished, asks = true)
        val id = "asks-${System.nanoTime()}"
        shows(id, asked)
        finished("claude", "done after that")
        assertNotEquals(shown("done after that")!!.group, shown("asked at the end")!!.group)

        shows(id, Note("studio", "", at, "Studio Mac", "", NoteWhat.Over(id)))
        until { shown("asked at the end") == null }
        assertNull(shown("asked at the end"))
        assertNotNull(shown("done after that"))
    }

    /** Opened, a question says what each choice means, and its header which folder it is about. */
    @Test
    fun aQuestionSaysWhatItsChoicesMeanWhereThatFits() = open {
        fun asks(title: String, detail: String, free: Boolean = false): Notification {
            val id = "$title-${System.nanoTime()}"
            val choices = listOf(NoteChoice("a", "Friday", detail), NoteChoice("b", "Monday"), NoteChoice("c", "Never", "Nobody gets it"))
            val note = Note(
                "studio", "claude", System.currentTimeMillis().toULong(), title, "When does it go out?",
                NoteWhat.Question(id, "when", choices, free), folder = "website",
            )
            Notifications.shows(app, OpenedNote(note, "Studio Mac"), sealed = id, push = id, loud = true, handed = 0)
            until { shown(title) != null }
            return shown(title)!!
        }
        val short = asks("explained", "All users at once")
        assertEquals("website", short.extras.getCharSequence(Notification.EXTRA_SUB_TEXT).toString())
        assertEquals("When does it go out?", short.extras.getCharSequence(Notification.EXTRA_TEXT).toString())
        assertEquals(
            "When does it go out?\nFriday: All users at once\nNever: Nobody gets it",
            short.extras.getCharSequence(Notification.EXTRA_BIG_TEXT).toString(),
        )
        assertEquals(listOf("Friday", "Monday", "Never"), short.actions.map { it.title.toString() })

        val long = asks("too long", "All users at once. ".repeat(20))
        assertEquals("When does it go out?", long.extras.getCharSequence(Notification.EXTRA_BIG_TEXT).toString())
        assertEquals(3, long.actions.size)

        // With Reply there is no room for lines above the choices, and each says it on its button.
        fun rows(of: Notification): List<String> {
            lateinit var rows: List<String>
            screen.runOnUiThread {
                val view = of.bigContentView.apply(app, FrameLayout(app))
                rows = listOf(R.id.c0, R.id.c1, R.id.c2).map { view.findViewById<TextView>(it).text.toString() }
            }
            return rows
        }
        assertEquals(listOf("Friday\nAll users at once", "Monday", "Never\nNobody gets it"), rows(asks("in rows", "All users at once", free = true)))
    }

    /** The app was left with one session open, and another one is done too. */
    @Test
    fun onlyTheSessionThatIsLookedAtLosesItsNotification() = open { scenario ->
        tap(Notifications.open(app, "studio", "codex"))
        page { onPage("codex") }
        InstrumentationRegistry.getInstrumentation().uiAutomation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_HOME)
        until { scenario.state == Lifecycle.State.CREATED }
        finished("codex", "the one that was open")
        finished("claude", "the other one")

        tap(Notifications.open(app, "studio", "claude"))
        page { onPage("claude") && shown("the other one") == null }
        assertNotNull(shown("the one that was open"))

        // Back in the first one, and away; it is seen as soon as the app comes back, without a tap on it.
        tap(Notifications.open(app, "studio", "codex"))
        page { onPage("codex") && shown("the one that was open") == null }
        InstrumentationRegistry.getInstrumentation().uiAutomation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_HOME)
        until { scenario.state == Lifecycle.State.CREATED }
        finished("codex", "done while away")
        app.startActivity(app.packageManager.getLaunchIntentForPackage(app.packageName)!!)
        page { shown("done while away") == null }
        scenario.onActivity { app.model(null).go(Go.Home) }
    }

    /** The question that was tapped stays open, and the person goes on to another session that asks. */
    @Test
    fun aTappedQuestionCountsOnlyOnThePageOfItsSession() = open { scenario ->
        val model = app.model(null)
        val core = model.core as FakeCore
        val codex = SessionRef("studio", "codex")
        val (_, tapped) = push("studio", "the tapped one")
        val (_, second) = push("studio", "the second one there")
        val (_, other) = push("studio", "the one of the other session", "codex")
        until { shown("the one of the other session") != null }
        try {
            // The list of what is asked comes only later.
            tap(Notifications.open(app, "studio", "claude", OpenAsk.key("studio", tapped)))
            page { onPage("claude") && shown("the tapped one") == null }
            assertNotNull(shown("the second one there"))
            assertNotNull(shown("the one of the other session"))

            scenario.onActivity {
                core.asks(listOf(tapped to "claude", second to "claude", other to "codex").map { (id, session) ->
                    FakeData.migration().copy(id = id, session = session)
                })
            }
            page { model.cards(codex).isNotEmpty() }
            scenario.onActivity { model.go(Go.Open(codex)) }
            page { onPage("codex") && shown("the one of the other session") == null }
            assertNotNull(shown("the second one there"))
        } finally {
            scenario.onActivity {
                core.asks(emptyList())
                model.go(Go.Home)
            }
        }
    }

    /** Android brought the app back with the page it was left on, and the tap leads to another. */
    @Test
    fun aPageThatATapOnlyPassesKeepsItsNotification() = open { scenario ->
        val model = app.model(null)
        val claude = SessionRef("studio", "claude")
        finished("claude", "done and not looked at")
        try {
            scenario.onActivity {
                model.arriving = true
                model.go(Go.Open(claude))
            }
            page { onPage("claude") }
            Thread.sleep(1_000)
            assertNotNull(shown("done and not looked at"))

            scenario.onActivity {
                model.arriving = false
                model.go(Go.Open(SessionRef("studio", "codex")))
            }
            page { onPage("codex") }
            assertNotNull(shown("done and not looked at"))

            scenario.onActivity { model.go(Go.Open(claude)) }
            page { onPage("claude") && shown("done and not looked at") == null }
        } finally {
            scenario.onActivity {
                model.arriving = false
                model.go(Go.Home)
            }
        }
    }

    @Test
    fun whatWasPostedAboutAComputerGoesWithIt() = open { scenario ->
        push("box", "from the computer that goes")
        push("studio", "from one that stays")
        until { shown("from the computer that goes") != null && shown("from one that stays") != null }
        assertNotNull(shown("from the computer that goes"))

        scenario.onActivity {
            val model = app.model(null)
            model.scope.launch { model.core.removeMachine("box") }
        }
        until { shown("from the computer that goes") == null }
        assertNull(shown("from the computer that goes"))
        assertNotNull(shown("from one that stays"))
    }
}
