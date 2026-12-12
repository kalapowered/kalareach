package to.kala.reach

import android.os.Bundle
import android.os.Environment
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import to.kala.reach.companion.mobile.CallBridgeHolder
import to.kala.reach.companion.mobile.CurrentTokenHolder
import to.kala.reach.companion.push.FirebaseCurrentToken
import to.kala.reach.companion.voice.PeerHook
import to.kala.reach.companion.voice.VoiceCallBridge

private const val AFTER_UPDATE = "to.kala.reach.webview.returned"

class MainActivity : TauriActivity() {
  private var afterUpdate = false
  private var page: WebView? = null

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    page = webView
    ViewCompat.requestApplyInsets(findViewById(android.R.id.content))
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    val restored = savedInstanceState?.takeUnless { it.containsKey(UPDATE_STATE) }
    // Android may supply the original task intent again on a later recreation.
    if (savedInstanceState != null && (restored == null || restored.containsKey(AFTER_UPDATE))) {
      afterUpdate = true
      val pending = savedInstanceState.getBoolean(if (restored == null) UPDATE_STATE else AFTER_UPDATE)
      setIntent(freshLaunch(this, pending))
    }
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
    if (restored == null) removeCameraPhotos()
    super.onCreate(restored)
    installKeyboardInsets(findViewById(android.R.id.content)) { page }
  }

  override fun onSaveInstanceState(outState: Bundle) {
    super.onSaveInstanceState(outState)
    // PlatformPlugin removes the route from this intent as soon as it reads it.
    if (afterUpdate) outState.putBoolean(AFTER_UPDATE, intent.requestsAttention())
  }

  override fun onRestoreInstanceState(savedInstanceState: Bundle) {
    super.onRestoreInstanceState(if (savedInstanceState.containsKey(UPDATE_STATE)) Bundle() else savedInstanceState)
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
}
