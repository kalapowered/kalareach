package to.kala.reach.companion.mobile

import java.io.File
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class WebViewProviderTest {
    private val provider = "com.google.android.webview"

    @Test
    fun the_floor_matches_the_application_bundle() {
        val vite = File(System.getProperty("kr.fixtures"), "../../../vite.config.ts").readText()
        assertTrue(vite.contains("target: ['chrome${WebViewProvider.MINIMUM}',"))
    }

    @Test
    fun the_current_package_must_meet_the_floor() {
        for (version in listOf("91.0.4472.114", "119.9.9999.99")) {
            assertFalse(WebViewProvider(provider, version).supported)
        }
        for (version in listOf("120.0.6099.43", "133.0.6943.137")) {
            assertTrue(WebViewProvider(provider, version).supported)
        }
    }

    @Test
    fun missing_or_invalid_providers_cannot_start_the_app_or_name_a_store_item() {
        for (name in listOf(null, "", "bad", "com.test&referrer=other", "com.example/invalid")) {
            val current = WebViewProvider(name, "133.0.6943.137")
            assertNull(current.packageId)
            assertFalse(current.supported)
        }
    }

    @Test
    fun an_unreadable_version_cannot_start_the_app() {
        for (version in listOf(null, "", "+120", "120.", "120..1", "120.x", "99999999999999.0")) {
            assertFalse(WebViewProvider(provider, version).supported)
        }
    }
}
