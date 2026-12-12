package to.kala.reach

import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import to.kala.reach.companion.mobile.CallBridgeHolder
import to.kala.reach.companion.mobile.CurrentTokenHolder
import to.kala.reach.companion.push.FirebaseCurrentToken
import to.kala.reach.companion.voice.PeerHook
import to.kala.reach.companion.voice.VoiceCallBridge

class MainActivity : TauriActivity() {
  private var page: WebView? = null

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    page = webView
    ViewCompat.requestApplyInsets(findViewById(android.R.id.content))
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    // Before the platform plugin loads, which finds the voice call through this. It holds the
    // application's context and no activity, so a call outlives the activity that started it, and
    // it is made once for the process: a recreated activity finds the bridge the call is held by.
    CallBridgeHolder.registerOnce { VoiceCallBridge(applicationContext) }
    // The other end of a device run's call, which only a debug build has and only when the run asked.
    PeerHook.start(applicationContext)
    // The way to ask the provider for its current token, which the platform plugin finds when the
    // application reads the token. Registered here because this module holds the provider's library.
    CurrentTokenHolder.registerOnce { FirebaseCurrentToken() }
    // A start with no saved state is a new one, and no file chooser is open yet, so a photo left in
    // the camera's folder was read by an earlier page or abandoned. It is emptied before the web
    // view exists, so a chooser cannot make a file while this runs.
    if (savedInstanceState == null) removeCameraPhotos()
    super.onCreate(savedInstanceState)
    // Older WebViews can keep the full viewport behind the keyboard. Reserve the space
    // here once. getInsets takes the maximum on each side where the keyboard and bars overlap.
    ViewCompat.setOnApplyWindowInsetsListener(findViewById(android.R.id.content)) { content, insets ->
      val edges = WindowInsetsCompat.Type.systemBars() or
        WindowInsetsCompat.Type.displayCutout() or
        WindowInsetsCompat.Type.ime()
      val padding = insets.getInsets(edges)
      content.setPadding(padding.left, padding.top, padding.right, padding.bottom)
      // Both viewports shrink together. Tell the page only whether the keyboard is visible.
      val visible = insets.isVisible(WindowInsetsCompat.Type.ime())
      page?.evaluateJavascript(
        "document.documentElement?.toggleAttribute('data-native-ime', $visible)",
        null,
      )
      withoutPadding(insets, edges)
    }
  }

  /**
   * Removes the photos the web view's camera path leaves behind: it makes a file in this
   * application's Pictures folder under its external files before the camera opens, and keeps it.
   * Only the files directly in the folder the platform names are removed, each as the folder lists it.
   */
  private fun removeCameraPhotos() {
    val folder = getExternalFilesDir(Environment.DIRECTORY_PICTURES) ?: return
    folder.listFiles()?.forEach { photo -> if (photo.isFile) photo.delete() }
  }

  /** Do not let the WebView apply the same space again. */
  @Suppress("DEPRECATION")
  private fun withoutPadding(insets: WindowInsetsCompat, edges: Int): WindowInsetsCompat {
    val remaining = WindowInsetsCompat.Builder(insets)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
      remaining.setInsets(edges, Insets.NONE)
    } else {
      // Android 10 reports the bars and keyboard together in the system window insets.
      remaining.setSystemWindowInsets(Insets.NONE).setStableInsets(Insets.NONE)
    }
    return remaining.build().consumeDisplayCutout()
  }
}
