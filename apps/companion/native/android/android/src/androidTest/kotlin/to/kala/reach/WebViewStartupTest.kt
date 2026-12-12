package to.kala.reach

import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.webkit.WebView
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import to.kala.reach.companion.mobile.NotificationRoute
import to.kala.reach.companion.mobile.WebViewProvider
import to.kala.reach.platform.rememberAttention
import to.kala.reach.platform.requestsAttention
import to.kala.reach.platform.takeAttention

@RunWith(AndroidJUnit4::class)
class WebViewStartupTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext

    @Test
    fun onlyTheMainWindowDependsOnTheSelectedProvider() {
        assertEquals(StartupFactory::class.java.name, context.applicationInfo.appComponentFactory)
        val selected = WebView.getCurrentWebViewPackage()
        val supported = WebViewProvider(selected?.packageName, selected?.versionName).supported
        val expected = if (supported) MainActivity::class.java else WebViewUpdateActivity::class.java
        val factory = StartupFactory()
        val classes = mutableListOf<Class<*>>()
        val other = KeyboardInsetsActivity::class.java
        // Construct the activities without attaching a Tauri window to the instrumentation process.
        instrumentation.runOnMainSync {
            for (action in listOf(Intent.ACTION_MAIN, Intent.ACTION_VIEW)) {
                val launch = Intent(action).setClass(context, MainActivity::class.java)
                val main = factory.instantiateActivity(context.classLoader, MainActivity::class.java.name, launch)
                classes.add(main.javaClass)
            }
            classes.add(factory.instantiateActivity(context.classLoader, other.name, Intent(context, other)).javaClass)
        }
        assertEquals(listOf(expected, expected, other), classes)
    }

    @Test
    fun theStoreReceivesOnlyTheProviderId() {
        assertNull(storeListing(WebViewProvider(null, null)))
        val intent = requireNotNull(storeListing(WebViewProvider("com.google.android.webview", "91.0.4472.114")))
        assertEquals(Intent.ACTION_VIEW, intent.action)
        assertEquals("market://details?id=com.google.android.webview", intent.dataString)
        assertEquals("com.android.vending", intent.`package`)
        assertNull(intent.extras)
        assertNull(intent.clipData)
        assertNull(intent.selector)
        assertEquals(0, intent.flags)
    }

    @Test
    fun onlyAnAttentionTapCanSupplyTheRestartRoute() {
        val tap = Intent(Intent.ACTION_MAIN).apply {
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            clipData = ClipData.newPlainText("unused", "ignored")
            putExtra("unknown", "ignored")
            putExtra(NotificationRoute.EXTRA, NotificationRoute.ATTENTION)
        }
        assertTrue(tap.requestsAttention())
        val fresh = freshLaunch(context, tap.requestsAttention())
        assertEquals(MainActivity::class.java.name, fresh.component?.className)
        assertEquals(Intent.ACTION_MAIN, fresh.action)
        assertEquals(setOf(NotificationRoute.EXTRA), fresh.extras?.keySet())
        assertEquals(NotificationRoute.ATTENTION, fresh.getStringExtra(NotificationRoute.EXTRA))
        assertNull(fresh.data)
        assertNull(fresh.clipData)
        assertEquals(0, fresh.flags)

        val callback = Uri.parse("https://reach.kala.to/app/oauth/callback")
        for (incoming in listOf(
            Intent(tap).setAction(Intent.ACTION_VIEW),
            Intent(tap).setData(callback),
            Intent(tap).setAction(Intent.ACTION_VIEW).setData(callback),
            Intent(tap).putExtra(NotificationRoute.EXTRA, "unknown"),
        )) {
            assertFalse(incoming.requestsAttention())
            val restart = freshLaunch(context, incoming.requestsAttention())
            assertNull(restart.extras)
            assertNull(restart.data)
            assertNull(restart.clipData)
        }
    }

    private fun withWindow(check: (KeyboardInsetsActivity) -> Unit) {
        ActivityScenario.launch(KeyboardInsetsActivity::class.java).use { scenario ->
            scenario.onActivity { host ->
                val original = host.intent
                try {
                    check(host)
                } finally {
                    host.intent = original
                }
            }
        }
    }

    @Test
    fun aLiveBrowserResultNeitherSuppliesNorReplacesATap() {
        withWindow { host ->
            host.intent = freshLaunch(host, true)
            host.rememberAttention(host.intent)
            assertEquals(NotificationRoute.ATTENTION, host.intent.takeAttention())
            assertNull(host.intent.takeAttention())

            val callback = Intent(Intent.ACTION_VIEW, Uri.parse("https://reach.kala.to/app/oauth/callback"))
                .putExtra(NotificationRoute.EXTRA, NotificationRoute.ATTENTION)
            host.rememberAttention(callback)
            assertFalse("Strip rejected notification", callback.hasExtra(NotificationRoute.EXTRA))
            assertNull(host.intent.takeAttention())

            val tap = freshLaunch(host, true)
            host.rememberAttention(tap)
            host.rememberAttention(callback)
            assertEquals(Intent.ACTION_VIEW, callback.action)
            assertEquals("/app/oauth/callback", callback.data?.path)
            assertEquals(NotificationRoute.ATTENTION, host.intent.takeAttention())
            host.rememberAttention(tap)
            assertNull(host.intent.takeAttention())
        }
    }

    @Test
    fun eachWindowRestoresOnlyPendingAttentionAndItsOwnState() {
        withWindow { host ->
            val stale = Intent(Intent.ACTION_VIEW, Uri.parse("https://reach.kala.to/app/oauth/callback"))
                .putExtra("ignored", true)
                .putExtra(NotificationRoute.EXTRA, NotificationRoute.ATTENTION)
            val plain = Bundle().apply { putInt("window", 1) }
            assertSame(plain, plain.mainState())
            assertNull(plain.updateState())
            assertFalse(plain.pendingAttention(freshLaunch(host, true)))
            host.intent = stale
            host.restoreMainLaunch(null)
            assertSame(stale, host.intent)
            assertNull("Strip cold extras", stale.extras)
            assertEquals("/app/oauth/callback", stale.data?.path)
            host.intent = freshLaunch(host, false).putExtra(NotificationRoute.EXTRA, 123)
            host.restoreMainLaunch(null)
            assertFalse(host.intent.hasExtra(NotificationRoute.EXTRA))
            host.intent = freshLaunch(host, true)
            host.restoreMainLaunch(null)
            assertEquals(NotificationRoute.ATTENTION, host.intent.takeAttention())

            for (pending in listOf(true, false)) {
                val update = Bundle().apply { putBoolean(UPDATE_STATE, pending) }
                assertNull(update.mainState())
                assertSame(update, update.updateState())
                host.intent = stale
                host.restoreMainLaunch(update)
                assertNull(host.intent.data)
                assertFalse(host.intent.hasExtra("ignored"))
                assertEquals(pending, host.intent.requestsAttention())

                val main = Bundle().apply { saveMainRoute(host.intent) }
                assertSame(main, main.mainState())
                assertEquals(pending, main.pendingAttention(freshLaunch(host, !pending)))
                host.intent = stale
                host.restoreMainLaunch(main)
                assertNull(host.intent.data)
                assertEquals(if (pending) NotificationRoute.ATTENTION else null, host.intent.takeAttention())

                val consumed = Bundle().apply { saveMainRoute(host.intent) }
                host.intent = freshLaunch(host, true)
                host.restoreMainLaunch(consumed)
                assertNull(host.intent.takeAttention())
            }
        }
    }
}
