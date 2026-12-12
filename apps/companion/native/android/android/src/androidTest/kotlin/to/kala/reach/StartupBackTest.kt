package to.kala.reach

import android.view.ViewGroup
import android.webkit.WebChromeClient
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.core.view.descendants
import androidx.lifecycle.ViewModelProvider
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.webkit.WebViewFeature
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class StartupBackTest {
    @Test
    fun theCurrentDocumentReleasesEachPressOnceAfterRecreation() {
        assertTrue(WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER))
        val delivered = LinkedBlockingQueue<String>(8)
        var deadline = 0L
        ActivityScenario.launch(KeyboardInsetsActivity::class.java).use { scenario ->
            scenario.onActivity { activity ->
                val registration = ViewModelProvider(activity)[BackRegistration::class.java]
                val dispatcher = activity.onBackPressedDispatcher
                dispatcher.addCallback(activity, object : OnBackPressedCallback(true) {
                    override fun handleOnBackPressed() {
                        delivered.offer("old")
                    }
                })
                StartupBack(activity, registration.pending).install()
                dispatcher.onBackPressed()
                dispatcher.onBackPressed()
                assertTrue("Back waits for the page", delivered.isEmpty())
                assertTrue(registration.pending.waiting)
                deadline = registration.pending.deadline
            }
            scenario.recreate()
            scenario.onActivity { activity ->
                val registration = ViewModelProvider(activity)[BackRegistration::class.java]
                assertTrue("The replacement inherits the presses", registration.pending.waiting)
                val dispatcher = activity.onBackPressedDispatcher
                assertEquals(deadline, registration.pending.deadline)
                val back = StartupBack(activity, registration.pending)
                back.install()
                dispatcher.addCallback(activity, object : OnBackPressedCallback(true) {
                    override fun handleOnBackPressed() {
                        delivered.offer("framework")
                    }
                })
                val content = activity.findViewById<ViewGroup>(android.R.id.content)
                val web = content.descendants.filterIsInstance<WebView>().first()
                back.attach(web)
                dispatcher.onBackPressed()
                assertTrue("The page has no listener yet", delivered.isEmpty())
                web.webChromeClient = object : WebChromeClient() {
                    override fun onReceivedTitle(view: WebView, title: String) {
                        if (title.startsWith("delivered")) delivered.offer(title)
                    }
                }
                web.loadDataWithBaseURL(
                    "http://tauri.localhost/",
                    """<!doctype html><script>
                      let count = 0;
                      krBackState.onmessage = ({ data }) => {
                        if (data === 'probe') krBackState.postMessage('ready');
                        if (data === 'check') {
                          krBackState.postMessage('present');
                          krBackState.postMessage('present');
                        }
                        if (data === 'back') {
                          count++;
                          if (count >= 3) document.title = 'delivered ' + count;
                        }
                      };
                      krBackState.postMessage('opening');
                    </script>""",
                    "text/html", "UTF-8", null,
                )
            }
            assertEquals("The current stack receives three presses", "delivered 3", delivered.poll(5, TimeUnit.SECONDS))
            scenario.onActivity { activity ->
                val registration = ViewModelProvider(activity)[BackRegistration::class.java]
                assertFalse(registration.pending.waiting)
                activity.onBackPressedDispatcher.onBackPressed()
            }
            assertEquals("The next Back reaches the same stack", "delivered 4", delivered.poll(5, TimeUnit.SECONDS))
            assertNull(delivered.poll(300, TimeUnit.MILLISECONDS))
        }
    }
}
