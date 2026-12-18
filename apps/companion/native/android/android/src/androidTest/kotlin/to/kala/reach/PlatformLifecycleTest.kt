package to.kala.reach

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.SystemClock
import androidx.core.app.ActivityCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import app.tauri.plugin.Invoke
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import to.kala.reach.companion.mobile.OwnerAsk
import to.kala.reach.platform.OwnerPrompt
import to.kala.reach.platform.PlatformPlugin

@RunWith(AndroidJUnit4::class)
class PlatformLifecycleTest {
    private val auth = """{"mode":"authTab","attempt":"one","url":"https://example.org/",
        "httpsHost":"example.org","httpsPath":"/return","scheme":"https"}"""

    // Jackson belongs to Tauri's implementation, outside the app's compile classpath.
    private fun request(replies: MutableList<JSONObject>, args: String = "{}"): Invoke {
        val constructor = Invoke::class.java.constructors.single()
        val mapper = constructor.parameterTypes.last().getConstructor().newInstance()
        val send: (Long, String) -> Unit = { _, text -> replies.add(JSONObject(text)) }
        return constructor.newInstance(1L, "request", 0L, 1L, send, args, mapper) as Invoke
    }

    private fun withQuestions(run: (ActivityScenario<PlatformTestActivity>, List<Int>) -> Unit) {
        val codes = mutableListOf<Int>()
        ActivityCompat.setPermissionCompatDelegate(object : ActivityCompat.PermissionCompatDelegate {
            override fun requestPermissions(activity: Activity, permissions: Array<out String>, code: Int) =
                activity is PlatformTestActivity && codes.add(code)

            override fun onActivityResult(activity: Activity, code: Int, result: Int, data: Intent?) = false
        })
        try {
            ActivityScenario.launch(PlatformTestActivity::class.java).use { run(it, codes) }
        } finally {
            ActivityCompat.setPermissionCompatDelegate(null)
        }
    }

    @Test
    fun theReplacementReceivesTheOriginalBrowserResult() {
        val replies = mutableListOf<JSONObject>()
        ActivityScenario.launch(PlatformTestActivity::class.java).use { scenario ->
            var code = -1
            scenario.onActivity {
                it.platform.authenticate(request(replies, auth))
                code = it.browserRequest
                assertTrue(code >= 0)
                assertTrue(replies.isEmpty())
            }
            scenario.recreate()
            scenario.onActivity {
                val uri = Uri.parse("https://example.org/return")
                it.activityResultRegistry.dispatchResult(code, Activity.RESULT_OK, Intent(Intent.ACTION_VIEW, uri))
                assertEquals("Rebind the browser result", 1, replies.size)
                assertEquals("result", replies.single().getString("kind"))
                assertEquals(uri.toString(), replies.single().getString("url"))
            }
        }
    }

    @Test
    fun aCameraAnswerBelongsOnlyToItsOriginalWindow() {
        withQuestions { scenario, codes ->
            val replies = mutableListOf<JSONObject>()
            scenario.onActivity {
                it.platform.scanCamera(request(replies))
                assertEquals(1, codes.size)
                assertTrue(replies.isEmpty())
            }
            scenario.recreate()
            scenario.onActivity {
                assertEquals("Cancel the old camera question", 1, replies.size)
                assertEquals("cancelled", replies.single().getString("outcome"))
                it.platform.scanCamera(request(replies))
                assertEquals(2, codes.size)
                it.onRequestPermissionsResult(codes.first(), emptyArray(), intArrayOf())
                assertEquals(1, replies.size)
                it.onRequestPermissionsResult(codes.last(), emptyArray(), intArrayOf())
                assertEquals(2, replies.size)
            }
        }
    }

    @Test
    fun pausedWindowsCannotStartPromptsOrSignIn() {
        withQuestions { scenario, codes ->
            scenario.moveToState(Lifecycle.State.STARTED)
            scenario.onActivity {
                val replies = mutableListOf<JSONObject>()
                it.platform.scanCamera(request(replies))
                assertTrue("No paused camera", codes.isEmpty())
                it.platform.authenticate(request(replies, auth))
                assertEquals("No paused browser", -1, it.browserRequest)
                it.platform.presence(request(replies, """{"reason":"test","withinMs":0}"""))
                assertEquals("cancelled", replies[0].getString("outcome"))
                assertEquals("failed", replies[1].getString("kind"))
                assertEquals("No paused owner prompt", "not_confirmed", replies[2].getString("outcome"))
            }
        }
    }

    @Test
    fun aLinkHandOffWithNoScreenIsRefused() {
        val replies = mutableListOf<JSONObject>()
        var plugin: PlatformPlugin? = null
        ActivityScenario.launch(PlatformTestActivity::class.java).use { scenario ->
            scenario.onActivity { plugin = it.platform }
        }
        checkNotNull(plugin).openLink(request(replies, """{"href":"https://example.org/"}"""))
        assertEquals("Answer once", 1, replies.size)
        assertEquals("Refuse with no screen", "refused", replies.single().getString("result"))
    }

    @Test
    fun onlyResumeDeliversThePendingCameraAnswer() {
        withQuestions { scenario, codes ->
            val replies = mutableListOf<JSONObject>()
            scenario.onActivity { it.platform.scanCamera(request(replies)) }
            scenario.moveToState(Lifecycle.State.STARTED)
            scenario.onActivity {
                it.onRequestPermissionsResult(codes.single(), emptyArray(), intArrayOf())
                assertTrue("Wait for resume", replies.isEmpty())
            }
            scenario.moveToState(Lifecycle.State.RESUMED)
            scenario.onActivity { assertEquals("Resume the pending camera", 1, replies.size) }
        }
    }

    @Test
    fun aCallCannotTakeTheNotificationAnswer() {
        withQuestions { scenario, codes ->
            scenario.onActivity {
                val push = mutableListOf<JSONObject>()
                val call = mutableListOf<JSONObject>()
                it.platform.pushAskPermission(request(push))
                it.platform.callOpen(request(call))
                val asks = Build.VERSION.SDK_INT >= 33
                assertEquals("Independent launchers", if (asks) 2 else 1, codes.distinct().size)
                it.onRequestPermissionsResult(codes.last(), arrayOf(Manifest.permission.RECORD_AUDIO),
                    intArrayOf(PackageManager.PERMISSION_DENIED))
                assertEquals("Only the call answered", 1, call.size)
                if (asks) {
                    assertTrue(push.isEmpty())
                    it.onRequestPermissionsResult(codes.first(), emptyArray(), intArrayOf())
                }
                assertEquals(1, push.size)
            }
        }
    }

    @Test
    fun recreationEndsBothPermissionRequests() {
        withQuestions { scenario, codes ->
            val push = mutableListOf<JSONObject>()
            val call = mutableListOf<JSONObject>()
            scenario.onActivity {
                it.platform.pushAskPermission(request(push))
                it.platform.callOpen(request(call))
                assertTrue(codes.isNotEmpty())
                assertTrue(call.isEmpty())
            }
            scenario.recreate()
            scenario.onActivity {
                assertEquals("Release the call", 1, call.size)
                assertEquals("Release notifications", 1, push.size)
                for (code in codes) it.onRequestPermissionsResult(code, emptyArray(), intArrayOf())
                assertEquals(1, call.size)
                assertEquals(1, push.size)
            }
        }
    }

    @Test
    fun confirmationExpiresEvenWhenTheHandlerHasNotRun() {
        ActivityScenario.launch(PlatformTestActivity::class.java).use { scenario ->
            scenario.onActivity { host ->
                for (pending in listOf(true, false)) for (expired in listOf(true, false)) {
                    val replies = mutableListOf<String>()
                    val prompt = OwnerPrompt(host, OwnerAsk.SCREEN_LOCK_ONLY, "test", 60000) { replies.add(it) }
                    val type = prompt.javaClass
                    type.getDeclaredField("deadline").apply {
                        isAccessible = true
                        setLong(prompt, SystemClock.elapsedRealtime() + if (expired) 0L else 60000L)
                    }
                    if (pending) {
                        type.getDeclaredField("successPending").apply {
                            isAccessible = true
                            setBoolean(prompt, true)
                        }
                        val observer = type.getDeclaredField("observer").apply { isAccessible = true }.get(prompt)
                        (observer as DefaultLifecycleObserver).onResume(host)
                    } else {
                        type.getDeclaredMethod("finish", String::class.java, Boolean::class.javaPrimitiveType)
                            .apply { isAccessible = true }.invoke(prompt, "confirmed", false)
                    }
                    assertEquals("Check elapsed time", if (expired) "not_confirmed" else "confirmed", replies.single())
                }
            }
        }
    }
}
