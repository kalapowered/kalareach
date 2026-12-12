package to.kala.reach

import android.app.Activity
import android.content.Intent
import android.webkit.WebView
import androidx.core.app.AppComponentFactory
import to.kala.reach.companion.mobile.WebViewProvider

// Tauri starts Rust in super.onCreate. Decide before Android constructs that activity.
class StartupFactory : AppComponentFactory() {
  override fun instantiateActivityCompat(cl: ClassLoader, className: String, intent: Intent?): Activity {
    if (className == MainActivity::class.java.name && !currentProvider().supported) {
      return WebViewUpdateActivity()
    }
    return super.instantiateActivityCompat(cl, className, intent)
  }
}

internal fun currentProvider(): WebViewProvider {
  val info = try {
    WebView.getCurrentWebViewPackage()
  } catch (_: RuntimeException) {
    null
  } catch (_: LinkageError) {
    null
  }
  return WebViewProvider(info?.packageName, info?.versionName)
}
