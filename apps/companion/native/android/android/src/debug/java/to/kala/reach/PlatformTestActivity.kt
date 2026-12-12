package to.kala.reach

import android.content.Intent
import android.os.Bundle
import androidx.activity.viewModels
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.ViewModel
import app.tauri.plugin.PluginManager
import to.kala.reach.platform.PlatformPlugin

class PlatformTestState : ViewModel() {
    var plugin: PlatformPlugin? = null
}

/** Exercise the Tauri lifecycle without opening a browser or starting the Rust runtime. */
class PlatformTestActivity : AppCompatActivity() {
    var browserRequest = -1
    private val state by viewModels<PlatformTestState>()
    val platform: PlatformPlugin get() = checkNotNull(state.plugin)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        PluginManager.onCreate(this)
        if (state.plugin == null) {
            state.plugin = PlatformPlugin(this)
            PluginManager.load(null, "platform-test", platform, "null")
        }
    }

    override fun onResume() {
        super.onResume()
        PluginManager.onResume(this)
    }

    override fun onDestroy() {
        super.onDestroy()
        PluginManager.onDestroy(this)
    }

    @Deprecated("Capture the request code without starting an external activity")
    override fun startActivityForResult(intent: Intent, requestCode: Int, options: Bundle?) {
        browserRequest = requestCode
    }
}
