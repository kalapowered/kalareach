package to.kala.reach

import android.os.Bundle
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.enableEdgeToEdge

// Closing the last Tauri window exits the process that runs instrumentation.
class KeyboardInsetsActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val page = WebView(this)
        page.settings.javaScriptEnabled = true
        setContentView(page)
        installKeyboardInsets(findViewById(android.R.id.content)) { page }
        page.loadData("<!doctype html><input>", "text/html", "UTF-8")
    }
}
