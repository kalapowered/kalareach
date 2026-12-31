// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.Answering
import to.kala.reach.model.AppModel
import to.kala.reach.model.OpenAsk
import to.kala.reach.model.Prefs
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.MachinesListener
import uniffi.kr_wire.Answer
import uniffi.kr_wire.AskOver

/** What the app shows of an answer that this phone gave in a notification. */
class NoteAnswerTest {
    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private val over = AskOver.Answered("Riley's phone", "Allowed")
    private val ask = FakeData.migration()
    private val id = OpenAsk.key("studio", ask.id)

    private lateinit var fake: FakeCore
    private lateinit var model: AppModel
    private lateinit var listener: MachinesListener

    @After
    fun end() = scope.cancel()

    private fun onMain(work: () -> Unit) = InstrumentationRegistry.getInstrumentation().runOnMainSync(work)

    private fun until(what: String, there: () -> Boolean) {
        val until = System.currentTimeMillis() + 5_000
        var so = false
        while (!so && System.currentTimeMillis() < until) {
            onMain { so = there() }
            if (!so) Thread.sleep(50)
        }
        assertTrue(what, so)
    }

    /** The computer is reached only after the tap, as when the tap starts the app. */
    private fun tapped() = onMain {
        fake = FakeCore(app, "quiet")
        val core = object : CoreInterface by fake {
            override fun watchMachines(listener: MachinesListener) =
                fake.watchMachines(listener).also { this@NoteAnswerTest.listener = listener }
        }
        model = AppModel(app, core, Prefs(app), scope)
        model.noteSends(id, Answer.Allow(null))
        fake.asks(listOf(ask))
    }

    @Test
    fun itsCardSaysAllowedAndNotThatThisPhoneWasFaster() {
        tapped()
        until("its card is on its way") { model.answering[id]?.state == Answering.State.Sending }
        assertEquals(R.string.allowed, model.answering[id]!!.word)
        listener.askOver("studio", ask.id, over)
        onMain { assertTrue(model.noteSent(id, arrived = true)) }
        until("the card says so") { model.answering[id]?.state == Answering.State.Done }
        until("the card goes") { model.answering[id] == null }
        onMain {
            assertNull(model.overtaken[id])
            assertTrue(model.openAsks.none { it.id == id })
        }
    }

    @Test
    fun oneThatFailedLeavesTheCardToBeAnswered() {
        tapped()
        until("its card is on its way") { model.answering[id] != null }
        onMain {
            assertTrue(model.noteSent(id, arrived = false))
            assertFalse("there is no card for it", model.noteSent(OpenAsk.key("studio", "another"), arrived = false))
            assertNull(model.answering[id])
            assertTrue(model.openAsks.any { it.id == id })
        }
        // Then somebody else is really faster.
        listener.askOver("studio", ask.id, over)
        until("it says who answered") { model.overtaken[id] != null }
        assertNotNull(model.overtaken[id])
    }
}
