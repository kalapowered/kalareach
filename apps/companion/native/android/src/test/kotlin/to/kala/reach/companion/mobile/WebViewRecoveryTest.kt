package to.kala.reach.companion.mobile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import to.kala.reach.companion.mobile.WebViewRecovery.Action
import to.kala.reach.companion.mobile.WebViewRecovery.Event

class WebViewRecoveryTest {
    private val missing = WebViewProvider(null, null)
    private val old = WebViewProvider("com.google.android.webview", "91.0.4472.114")
    private val current = WebViewProvider("com.google.android.webview", "133.0.6943.137")

    @Test
    fun only_an_explicit_press_opens_the_listing() {
        val page = WebViewRecovery()
        for (event in listOf(Event.DISPLAY, Event.INTENT, Event.RETURN)) {
            assertEquals(Action.OFFER_STORE, page.check(old, event))
            assertFalse(page.showHint)
        }
        assertEquals(Action.OFFER_STORE, page.check(old, Event.RETRY))
        assertTrue(page.showHint)
        assertEquals(Action.OPEN_STORE, page.check(old, Event.STORE_PRESS))
    }

    @Test
    fun retry_checks_again_after_the_provider_was_missing() {
        val page = WebViewRecovery()
        assertEquals(Action.SETTINGS, page.check(missing, Event.DISPLAY))
        assertTrue(page.showHint)
        assertEquals(Action.SETTINGS, page.check(missing, Event.STORE_PRESS))
        assertEquals(Action.OFFER_STORE, page.check(old, Event.RETRY))
    }

    @Test
    fun a_failed_listing_does_not_block_a_new_provider_or_a_return() {
        val page = WebViewRecovery()
        assertEquals(Action.SETTINGS, page.check(old, Event.STORE_FAILED))
        val restored = WebViewRecovery(page.showHint, page.failedPackage)
        assertTrue(restored.showHint)
        assertEquals(Action.SETTINGS, restored.check(old, Event.DISPLAY))
        assertEquals(Action.SETTINGS, restored.check(old, Event.RETRY))
        assertEquals(Action.OFFER_STORE, restored.check(old, Event.RETURN))
        val other = WebViewProvider("com.android.webview", "119.0")
        assertEquals(Action.OFFER_STORE, page.check(other, Event.RETRY))
    }

    @Test
    fun a_return_or_retry_after_an_update_starts_one_window() {
        for (event in listOf(Event.RETURN, Event.RETRY, Event.STORE_PRESS, Event.INTENT)) {
            val page = WebViewRecovery()
            assertEquals(Action.START, page.check(current, event))
            assertEquals(Action.IGNORE, page.check(current, Event.RETURN))
            assertEquals(Action.IGNORE, page.check(old, Event.STORE_PRESS))
        }
    }

    @Test
    fun a_provider_change_during_creation_cannot_loop_between_windows() {
        val page = WebViewRecovery()
        assertEquals(Action.SETTINGS, page.check(current, Event.DISPLAY))
        assertEquals(Action.START, page.check(current, Event.RETRY))
    }
}
