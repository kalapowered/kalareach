// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import to.kala.reach.fake.FakeCore
import to.kala.reach.fake.FakeData
import to.kala.reach.model.AppModel
import to.kala.reach.model.SessionRef
import to.kala.reach.model.UnsentFile

/** What was written and not sent, through the end of the app. */
class UnsentTest {
    private val app = ApplicationProvider.getApplicationContext<ReachApp>()
    private val file = UnsentFile(app, "unsent-test.json")
    private val phone = InstrumentationRegistry.getInstrumentation()

    @After
    fun tidy() {
        file.discard()
        phone.runOnMainSync { (app.model("held").core as FakeCore).asks(emptyList()) }
    }

    @Test
    fun aMessageAndAnAnswerComeBackAndASecretDoesNot() {
        // Whatever the tests before this one have answered, one question waits.
        phone.runOnMainSync { (app.model("held").core as FakeCore).asks(listOf(FakeData.plan())) }
        phone.waitForIdleSync()
        phone.runOnMainSync {
            val model = app.model("held")
            val open = model.openAsks.first()
            val ref = SessionRef(open.machine.id, "unsent")
            val gone = SessionRef("a computer that was removed", "unsent")
            val long = "half of it, \"quoted\"\n".repeat(5_000)
            for (one in listOf(ref, gone)) model.conversation(one).words.setTextAndPlaceCursorAtEnd(long)
            val card = model.work(open)
            card.say = "not like this"
            card.picked["which"] = setOf("a", "b")
            card.typed["where"] = "over there"
            card.typed["password"] = "hidden"
            card.secrets += "password"
            file.write(model.unsent())

            val after = AppModel(app, model.core, app.prefs, app.scope)
            after.restore(file.read()!!)
            assertEquals(long, after.conversation(ref).draft)
            assertEquals("", after.conversation(gone).draft)
            val back = after.work(open)
            assertEquals("not like this", back.say)
            assertEquals(mapOf("which" to setOf("a", "b")), back.picked.toMap())
            assertEquals(mapOf("where" to "over there"), back.typed.toMap())

            file.discard()
            assertNull(file.read())
            for (one in listOf(ref, gone)) {
                model.forget(one)
                after.forget(one)
            }
            card.say = null
            card.picked.clear()
            card.typed.clear()
        }
    }
}
