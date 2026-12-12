package to.kala.reach

import android.os.Build
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.WebView
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.descendants
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class KeyboardInsetsTest {
    @Suppress("DEPRECATION")
    private fun window(
        left: Int, bottom: Int, keyboard: Int, caption: Int = 0, cutout: Int = 0,
    ): WindowInsetsCompat {
        val builder = WindowInsetsCompat.Builder()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            builder.setVisible(WindowInsetsCompat.Type.ime(), keyboard > 0)
            builder.setInsets(WindowInsetsCompat.Type.captionBar(), Insets.of(0, caption, 0, 0))
            builder.setInsets(WindowInsetsCompat.Type.displayCutout(), Insets.of(0, 0, cutout, 0))
            builder.setInsets(WindowInsetsCompat.Type.statusBars(), Insets.of(0, 128, 0, 0))
            builder.setInsets(WindowInsetsCompat.Type.navigationBars(), Insets.of(left, 0, 0, bottom))
            builder.setInsets(WindowInsetsCompat.Type.ime(), Insets.of(0, 0, 0, keyboard))
        } else {
            builder.setStableInsets(Insets.of(left, 128, 0, bottom))
            builder.setSystemWindowInsets(Insets.of(left, 128, 0, maxOf(bottom, keyboard)))
        }
        return builder.build()
    }

    @Test
    fun reservesTheOverlapOnceWhenTheKeyboardOpensTurnsAndCloses() {
        ActivityScenario.launch(KeyboardInsetsActivity::class.java).use { scenario ->
            // The activity can resume before the initial document replaces about:blank.
            var ready = false
            for (attempt in 1..100) {
                scenario.onActivity { activity ->
                    val content = activity.findViewById<ViewGroup>(android.R.id.content)
                    val page = content.descendants.filterIsInstance<WebView>().firstOrNull()
                    ready = page != null && page.progress == 100 && page.url?.startsWith("data:") == true &&
                        page.isLaidOut && !content.isLayoutRequested
                }
                if (ready) break
                Thread.sleep(100)
            }
            assertTrue("The WebView loaded the keyboard document", ready)
            val visibility = LinkedBlockingQueue<String>(2)
            scenario.onActivity { activity ->
                @Suppress("DEPRECATION")
                assertEquals(
                    WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE,
                    activity.window.attributes.softInputMode and WindowManager.LayoutParams.SOFT_INPUT_MASK_ADJUST,
                )
                val content = activity.findViewById<ViewGroup>(android.R.id.content)
                val web = content.descendants.filterIsInstance<WebView>().first()
                // Check the actual window before dispatching any synthetic insets.
                val root = ViewCompat.getRootWindowInsets(content)
                assertNotNull("The window supplied insets", root)
                val edges = root!!.getInsets(
                    WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime() or
                        WindowInsetsCompat.Type.displayCutout(),
                )
                assertEquals(edges.left, web.left)
                assertEquals(edges.top, web.top)
                assertEquals(content.width - edges.right, web.right)
                assertEquals(content.height - edges.bottom, web.bottom)
                // Read what a child receives before the WebView can consume it.
                val probe = View(activity)
                content.addView(probe, 0, ViewGroup.LayoutParams(1, 1))
                var received: Insets? = null
                ViewCompat.setOnApplyWindowInsetsListener(probe) { _, insets ->
                    received = insets.getInsets(
                        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime() or
                            WindowInsetsCompat.Type.displayCutout(),
                    )
                    insets
                }

                fun checkWindow(
                    left: Int, bottom: Int, keyboard: Int, expected: Int, caption: Int = 0, cutout: Int = 0,
                ) {
                    received = null
                    val rest = ViewCompat.dispatchApplyWindowInsets(content, window(left, bottom, keyboard, caption, cutout))
                    val padding = Insets.of(
                        content.paddingLeft, content.paddingTop, content.paddingRight, content.paddingBottom,
                    )
                    assertEquals(Insets.of(left, maxOf(128, caption), cutout, expected), padding)
                    if (received != null || !rest.isConsumed) assertEquals(Insets.NONE, received)
                }

                try {
                    checkWindow(0, 63, 0, 63)
                    checkWindow(0, 63, 883, 883)
                    val read = "document.documentElement.hasAttribute('data-native-ime')"
                    web.evaluateJavascript(read) { visibility.offer(it) }
                    checkWindow(72, 0, 480, 480)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        checkWindow(72, 0, 480, 480, caption = 160, cutout = 84)
                    }
                    checkWindow(72, 0, 0, 0)
                    web.evaluateJavascript(read) { visibility.offer(it) }
                    checkWindow(0, 63, 0, 63)
                } finally {
                    content.removeView(probe)
                    ViewCompat.requestApplyInsets(content)
                }
            }
            assertEquals("true", visibility.poll(5, TimeUnit.SECONDS))
            assertEquals("false", visibility.poll(5, TimeUnit.SECONDS))
        }
    }
}
