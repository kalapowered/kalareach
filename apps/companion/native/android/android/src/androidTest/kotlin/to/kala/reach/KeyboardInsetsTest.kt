package to.kala.reach

import android.os.Build
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class KeyboardInsetsTest {
    @Suppress("DEPRECATION")
    private fun window(left: Int, bottom: Int, keyboard: Int): WindowInsetsCompat {
        val builder = WindowInsetsCompat.Builder()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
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
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { activity ->
                @Suppress("DEPRECATION")
                assertEquals(
                    WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE,
                    activity.window.attributes.softInputMode and WindowManager.LayoutParams.SOFT_INPUT_MASK_ADJUST,
                )
                val content = activity.findViewById<ViewGroup>(android.R.id.content)
                // Read what a child receives before the WebView can consume it.
                val probe = View(activity)
                content.addView(probe, 0, ViewGroup.LayoutParams(1, 1))
                var received: Insets? = null
                ViewCompat.setOnApplyWindowInsetsListener(probe) { _, insets ->
                    received = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime())
                    insets
                }

                fun checkWindow(left: Int, bottom: Int, keyboard: Int, expected: Int) {
                    received = null
                    val rest = ViewCompat.dispatchApplyWindowInsets(content, window(left, bottom, keyboard))
                    val padding = Insets.of(
                        content.paddingLeft, content.paddingTop, content.paddingRight, content.paddingBottom,
                    )
                    assertEquals(Insets.of(left, 128, 0, expected), padding)
                    if (received != null || !rest.isConsumed) assertEquals(Insets.NONE, received)
                }

                try {
                    checkWindow(0, 63, 0, 63)
                    checkWindow(0, 63, 883, 883)
                    checkWindow(72, 0, 480, 480)
                    checkWindow(72, 0, 0, 0)
                    checkWindow(0, 63, 0, 63)
                } finally {
                    content.removeView(probe)
                    ViewCompat.requestApplyInsets(content)
                }
            }
        }
    }
}
