package to.kala.reach

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Environment
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.core.view.ViewCompat
import androidx.lifecycle.ViewModel
import app.tauri.AppPlugin
import to.kala.reach.companion.mobile.CallBridgeHolder
import to.kala.reach.companion.mobile.CurrentTokenHolder
import to.kala.reach.companion.mobile.PendingBack
import to.kala.reach.companion.push.FirebaseCurrentToken
import to.kala.reach.companion.voice.PeerHook
import to.kala.reach.companion.voice.VoiceCallBridge
import to.kala.reach.platform.rememberAttention
import to.kala.reach.platform.requestsAttention

internal fun Bundle.saveMainRoute(launch: Intent) {
  putBoolean(MAIN_ATTENTION, launch.requestsAttention())
}

internal fun Activity.restoreMainLaunch(saved: Bundle?) {
  // Android may supply the original task intent again, even after the page consumed a tap.
  if (saved != null) setIntent(freshLaunch(this, saved.pendingAttention(intent)))
  else {
    // Wry reads its window id from extras. Only a saved window may supply that id.
    val pending = intent.requestsAttention()
    intent.replaceExtras(null as Bundle?)
    if (pending) setIntent(freshLaunch(this, true))
  }
}

// A replacement activity inherits this flag. A new process starts with its own Tauri setup.
internal class BackRegistration : ViewModel() {
  var bound = false
  val pending = PendingBack()
}

class MainActivity : TauriActivity() {
  private val backRegistration by viewModels<BackRegistration>()
  private val startupBack by lazy { StartupBack(this, backRegistration.pending) }
  private var page: WebView? = null

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    // Tauri installs AppPlugin once per process, but its Back callback belongs to the
    // original activity. Replace that plugin before the new page registers its listener.
    // Tauri attaches the WebView in onWebViewCreated after this hook.
    if (page == null && backRegistration.bound) {
      getPluginManager().load(null, "app", AppPlugin(this), "null")
    }
    backRegistration.bound = true
    startupBack.attach(webView)
    page = webView
    ViewCompat.requestApplyInsets(findViewById(android.R.id.content))
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    val restored = savedInstanceState.mainState()
    restoreMainLaunch(savedInstanceState)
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
    startupBack.install()
    installKeyboardInsets(findViewById(android.R.id.content)) { page }
  }

  override fun onNewIntent(intent: Intent) {
    rememberAttention(intent)
    super.onNewIntent(intent)
  }

  override fun onSaveInstanceState(outState: Bundle) {
    super.onSaveInstanceState(outState)
    outState.saveMainRoute(intent)
  }

  override fun onRestoreInstanceState(savedInstanceState: Bundle) {
    super.onRestoreInstanceState(savedInstanceState.mainState() ?: Bundle())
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
