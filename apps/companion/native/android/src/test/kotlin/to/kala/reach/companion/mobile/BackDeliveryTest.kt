package to.kala.reach.companion.mobile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class BackDeliveryTest {
    private val origin = "http://tauri.localhost"
    private val page = Any()
    private val delivery = BackDelivery()

    @Test
    fun acceptsOnlyTheBundledOrigin() {
        for (other in listOf("null", "http://tauri.localhost.evil.test", "https://tauri.localhost", "$origin:81")) {
            assertFalse(delivery.receive(other, true, page, "opening"))
        }
        assertTrue(delivery.receive(origin, true, page, "opening"))
        assertFalse(delivery.receive("http://localhost:4187", true, page, "ready"))
        assertEquals(BackDelivery.State.WAITING, delivery.state)
    }

    @Test
    fun rejectsSubframesEvenAtTheBundledOrigin() {
        assertFalse(delivery.receive(origin, false, page, "opening"))
        assertTrue(delivery.receive(origin, true, page, "opening"))
        assertFalse(delivery.receive(origin, false, page, "ready"))
        assertFalse(delivery.receive(origin, false, page, "failed"))
        assertEquals(BackDelivery.State.WAITING, delivery.state)
    }

    @Test
    fun rejectsStalePagesAndDuplicateRegistration() {
        assertTrue(delivery.receive(origin, true, page, "opening"))
        assertFalse(delivery.receive(origin, true, page, "opening"))
        assertTrue(delivery.receive(origin, true, page, "gone"))
        assertFalse(delivery.receive(origin, true, page, "opening"))
        val next = Any()
        assertTrue(delivery.receive(origin, true, next, "opening"))
        assertFalse(delivery.receive(origin, true, page, "ready"))
        assertFalse(delivery.receive(origin, true, page, "gone"))
        assertTrue(delivery.receive(origin, true, next, "ready"))
        assertFalse(delivery.receive(origin, true, next, "ready"))
        assertFalse(delivery.receive(origin, true, next, "failed"))
        assertEquals(BackDelivery.State.READY, delivery.state)
    }

    @Test
    fun rejectsUnknownAndOutOfOrderStates() {
        assertFalse(delivery.receive(origin, true, page, "ready"))
        assertFalse(delivery.receive(origin, true, page, "failed"))
        assertTrue(delivery.receive(origin, true, page, "opening"))
        for (bad in listOf(null, "", " ready", "READY", "back", "ready\n")) {
            assertFalse(delivery.receive(origin, true, page, bad))
        }
        assertEquals(BackDelivery.State.WAITING, delivery.state)
    }

    @Test
    fun aFailedRegistrationDoesNotBecomeReady() {
        assertTrue(delivery.receive(origin, true, page, "opening"))
        assertTrue(delivery.receive(origin, true, page, "failed"))
        assertFalse(delivery.receive(origin, true, page, "ready"))
        assertEquals(BackDelivery.State.FAILED, delivery.state)
        val unsupported = BackDelivery()
        unsupported.unavailable()
        assertEquals(BackDelivery.State.FAILED, unsupported.state)
    }

    @Test
    fun onlyEightEarlyPressesSurviveAndEachLeavesOnce() {
        val pending = PendingBack()
        repeat(20) { pending.press() }
        assertTrue(pending.waiting)
        assertEquals(8, pending.take())
        assertFalse(pending.waiting)
        assertEquals(0, pending.take())
        pending.press()
        assertEquals(1, pending.take())
        assertEquals(0, PendingBack().take())
    }
}
