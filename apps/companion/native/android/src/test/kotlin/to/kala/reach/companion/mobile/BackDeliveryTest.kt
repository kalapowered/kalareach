package to.kala.reach.companion.mobile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class BackDeliveryTest {
    private val origin = "http://tauri.localhost"
    private val page = Any()
    private val delivery = BackDelivery<Any>()

    @Test
    fun acceptsOnlyTheBundledOrigin() {
        for (other in listOf("null", "http://localhost:4187", "$origin.evil.test", "https://tauri.localhost", "$origin:81")) {
            assertFalse(BackDelivery.accepts(other, true, "opening"))
        }
        for (word in listOf("opening", "ready", "present")) {
            assertTrue(BackDelivery.accepts(origin, true, word))
            assertFalse(BackDelivery.accepts(origin, false, word))
        }
        for (word in listOf(null, "back", "ready\n", "probe", "gone", "failed", "check")) {
            assertFalse(BackDelivery.accepts(origin, true, word))
        }
    }

    @Test
    fun onlyTheProbedSenderCanBecomeCurrent() {
        val opening = checkNotNull(delivery.opening(page))
        assertFalse(delivery.ready(page))
        assertTrue(delivery.probe(opening))
        assertFalse(delivery.probe(opening))
        assertFalse(delivery.ready(Any()))
        assertTrue(delivery.ready(page))
        assertFalse(delivery.ready(page))
        assertSame(page, delivery.current)
    }

    @Test
    fun aReloadNeedsNoUnloadAndAnOldOpeningCannotReclaimThePage() {
        assertTrue(delivery.probe(checkNotNull(delivery.opening(page))))
        assertTrue(delivery.ready(page))
        val next = Any()
        val replacement = checkNotNull(delivery.opening(next))
        assertSame(page, delivery.current)
        assertTrue(delivery.probe(replacement))
        assertFalse(delivery.ready(page))
        assertTrue(delivery.ready(next))
        assertNull(delivery.opening(page))
        assertNull(delivery.opening(next))
        assertFalse(delivery.ready(page))
        assertFalse(delivery.probe(replacement))
        assertSame(next, delivery.current)
        val late = checkNotNull(delivery.opening(Any()))
        assertTrue(delivery.probe(late))
        assertSame(next, delivery.current)
    }

    @Test
    fun navigationAndPauseInvalidateOutstandingVisualCallbacks() {
        val first = checkNotNull(delivery.opening(page))
        val next = Any()
        val second = checkNotNull(delivery.opening(next))
        assertFalse(delivery.probe(first))
        assertFalse(delivery.ready(page))
        delivery.suspendProbe()
        assertFalse(delivery.probe(second))
        assertFalse(delivery.ready(next))
        assertTrue(delivery.probe(checkNotNull(delivery.candidate)))
        assertTrue(delivery.ready(next))
    }

    @Test
    fun onlyEightEarlyPressesSurviveAndEachLeavesOnce() {
        val pending = PendingBack()
        repeat(20) { pending.press(500L + it) }
        assertTrue(pending.waiting)
        assertEquals(10_500L, pending.deadline)
        assertEquals(8, pending.take())
        assertFalse(pending.waiting)
        assertEquals(0, pending.take())
        pending.press(50_000)
        assertEquals(60_000L, pending.deadline)
        assertEquals(1, pending.take())
        assertEquals(0, PendingBack().take())
    }
}
