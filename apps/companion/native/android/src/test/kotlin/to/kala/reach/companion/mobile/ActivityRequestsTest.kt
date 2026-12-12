package to.kala.reach.companion.mobile

import org.junit.Assert.assertEquals
import org.junit.Test
import to.kala.reach.companion.mobile.CameraPermission.Action

class ActivityRequestsTest {
    private val first = Any()
    private val second = Any()

    @Test
    fun onlyTheOriginalScreenCanConfirmOnce() {
        val answers = mutableListOf<String>()
        val request = ScreenRequest(first, "cancelled") { answers.add(it) }
        request.destroyed(second)
        request.finish(first, "confirmed")
        request.finish(first, "duplicate")
        request.destroyed(first)
        assertEquals(listOf("confirmed"), answers)
    }

    @Test
    fun recreationInvalidatesTheOldQuestion() {
        val answers = mutableListOf<String>()
        val previous = ScreenRequest(first, "cancelled") { answers.add(it) }
        previous.destroyed(first)
        previous.finish(first, "confirmed")
        ScreenRequest(first, "cancelled") { answers.add(it) }.finish(second, "confirmed")
        ScreenRequest(second, "cancelled") { answers.add(it) }.finish(second, "new")
        assertEquals(listOf("cancelled", "cancelled", "new"), answers)
    }

    @Test
    fun theScannerWaitsForTheForegroundAndChecksPermissionAgain() {
        val camera = CameraPermission()
        camera.answered(true)
        assertEquals(Action.WAIT, camera.take(resumed = false, granted = true))
        assertEquals(Action.SCAN, camera.take(resumed = true, granted = true))
        assertEquals(Action.WAIT, camera.take(resumed = true, granted = true))
        camera.answered(true)
        assertEquals(Action.CANCEL, camera.take(resumed = true, granted = false))
    }

    @Test
    fun interruptionDoesNotMeanDenial() {
        val camera = CameraPermission()
        camera.answered(null)
        assertEquals(Action.CANCEL, camera.take(resumed = true, granted = false))
        camera.answered(false)
        assertEquals(Action.DENIED, camera.take(resumed = true, granted = false))
    }

    @Test
    fun anImmediateRestoredResultReleasesBothRegistrations() {
        val events = mutableListOf<String>()
        val tab = AuthTabResult<Any, String>("A", "key") { events.add(it) }
        tab.bind(first) { key, _ ->
            events.add("launch $key")
            return@bind { events.add("remove first") }
        }
        tab.destroyed(first)
        tab.bind(second) { key, receive ->
            events.add("bind $key")
            receive("result")
            receive("duplicate")
            return@bind { events.add("remove second") }
        }
        tab.bind(first) { _, _ -> error("finished") }
        assertEquals(listOf("launch key", "remove first", "bind key", "result", "remove second"), events)
    }

    @Test
    fun aLateResultCannotReplaceTheNewRegistryAnswer() {
        val answers = mutableListOf<String>()
        val tab = AuthTabResult<Any, String>("A", "key") { answers.add(it) }
        lateinit var stale: (String) -> Unit
        lateinit var current: (String) -> Unit
        tab.bind(first) { _, receive ->
            stale = receive
            return@bind {}
        }
        tab.bind(first) { _, _ -> error("already bound") }
        tab.bind(second) { _, receive ->
            current = receive
            return@bind {}
        }
        tab.destroyed(first)
        stale("old")
        current("current")
        assertEquals(listOf("current"), answers)
    }

    @Test
    fun cancellationPreventsRebindingAndDelivery() {
        val answers = mutableListOf<String>()
        val tab = AuthTabResult<Any, String>("A", "first") { answers.add(it) }
        lateinit var old: (String) -> Unit
        tab.bind(first) { _, receive ->
            old = receive
            return@bind {}
        }
        tab.cancel()
        tab.bind(second) { _, _ -> throw AssertionError("cancelled") }
        val next = AuthTabResult<Any, String>("B", "second") { answers.add(it) }
        next.bind(second) { key, receive ->
            old("wrong")
            receive(key)
            return@bind {}
        }
        assertEquals(listOf("second"), answers)
    }
}
