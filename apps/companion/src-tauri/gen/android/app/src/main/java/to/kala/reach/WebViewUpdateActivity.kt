package to.kala.reach

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Parcelable
import android.util.SparseArray
import android.view.View
import android.widget.Button
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import to.kala.reach.companion.mobile.NotificationRoute
import to.kala.reach.companion.mobile.WebViewProvider
import to.kala.reach.companion.mobile.WebViewRecovery
import to.kala.reach.companion.mobile.WebViewRecovery.Action
import to.kala.reach.companion.mobile.WebViewRecovery.Event
import to.kala.reach.platform.requestsAttention

// The factory can choose a different class after a provider update or a process restart.
internal const val UPDATE_STATE = "to.kala.reach.webview.update"
internal const val MAIN_ATTENTION = "to.kala.reach.webview.returned"
private const val UPDATE_HINT = "to.kala.reach.webview.hint"
private const val FAILED_LISTING = "to.kala.reach.webview.listing"

internal fun Bundle?.updateState(): Bundle? = this?.takeIf { it.containsKey(UPDATE_STATE) }
internal fun Bundle?.mainState(): Bundle? = this?.takeUnless { it.containsKey(UPDATE_STATE) }

internal fun Bundle?.pendingAttention(launch: Intent): Boolean =
  if (this == null) launch.requestsAttention()
  else getBoolean(if (containsKey(UPDATE_STATE)) UPDATE_STATE else MAIN_ATTENTION)

internal fun freshLaunch(context: Context, attention: Boolean): Intent =
  Intent(context, MainActivity::class.java).apply {
    action = Intent.ACTION_MAIN
    if (attention) putExtra(NotificationRoute.EXTRA, NotificationRoute.ATTENTION)
  }

internal fun storeListing(provider: WebViewProvider): Intent? {
  val id = provider.packageId ?: return null
  val listing = Uri.Builder().scheme("market").authority("details").appendQueryParameter("id", id).build()
  return Intent(Intent.ACTION_VIEW, listing).setPackage("com.android.vending")
}

class WebViewUpdateActivity : Activity() {
  private var attention = false
  private lateinit var recovery: WebViewRecovery
  private var paused = false
  private var nightMode = Configuration.UI_MODE_NIGHT_UNDEFINED

  override fun onCreate(savedInstanceState: Bundle?) {
    val own = savedInstanceState.updateState()
    super.onCreate(own)
    attention = savedInstanceState.pendingAttention(intent)
    setIntent(freshLaunch(this, attention))
    recovery = WebViewRecovery(own?.getBoolean(UPDATE_HINT) == true, own?.getString(FAILED_LISTING))
    showPage()
    refresh(Event.DISPLAY)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    attention = attention || intent.requestsAttention()
    refresh(Event.INTENT)
  }

  override fun onPause() {
    paused = true
    super.onPause()
  }

  override fun onResume() {
    super.onResume()
    if (paused) {
      paused = false
      refresh(Event.RETURN)
    }
  }

  override fun onSaveInstanceState(outState: Bundle) {
    super.onSaveInstanceState(outState)
    outState.putBoolean(UPDATE_STATE, attention)
    outState.putBoolean(UPDATE_HINT, recovery.showHint)
    outState.putString(FAILED_LISTING, recovery.failedPackage)
  }

  override fun onRestoreInstanceState(savedInstanceState: Bundle) {
    super.onRestoreInstanceState(savedInstanceState.updateState() ?: Bundle())
  }

  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    if (nightMode != (newConfig.uiMode and Configuration.UI_MODE_NIGHT_MASK)) {
      val scroll = SparseArray<Parcelable>()
      findViewById<View>(R.id.update_page).saveHierarchyState(scroll)
      showPage()
      refresh(Event.DISPLAY)
      findViewById<View>(R.id.update_page).restoreHierarchyState(scroll)
    }
  }

  private fun refresh(event: Event, provider: WebViewProvider = currentProvider()) {
    when (val action = recovery.check(provider, event)) {
      Action.START -> {
        // singleTask would otherwise send this window its own launch as onNewIntent.
        val flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK
        startActivity(freshLaunch(this, attention).addFlags(flags))
      }
      Action.OPEN_STORE -> {
        val listing = storeListing(provider) ?: return
        try {
          startActivity(listing)
        } catch (_: ActivityNotFoundException) {
          refresh(Event.STORE_FAILED, provider)
        } catch (_: SecurityException) {
          refresh(Event.STORE_FAILED, provider)
        }
      }
      Action.OFFER_STORE, Action.SETTINGS -> showActions(action == Action.OFFER_STORE, event)
      Action.IGNORE -> Unit
    }
  }

  @Suppress("DEPRECATION")
  private fun showPage() {
    WindowCompat.setDecorFitsSystemWindows(window, false)
    if (Build.VERSION.SDK_INT < 35) {
      window.isStatusBarContrastEnforced = false
      window.statusBarColor = Color.TRANSPARENT
      window.navigationBarColor = Color.TRANSPARENT
    }
    window.isNavigationBarContrastEnforced = false
    nightMode = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
    val light = nightMode != Configuration.UI_MODE_NIGHT_YES
    WindowCompat.getInsetsController(window, window.decorView).apply {
      isAppearanceLightStatusBars = light
      isAppearanceLightNavigationBars = light
    }
    setContentView(R.layout.webview_update)
    val root = findViewById<View>(R.id.update_page)
    ViewCompat.setOnApplyWindowInsetsListener(root) { page, insets ->
      val edges = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
      page.setPadding(edges.left, edges.top, edges.right, edges.bottom)
      insets
    }
    ViewCompat.requestApplyInsets(root)
    findViewById<TextView>(R.id.update_help).text = getString(R.string.webview_help, WebViewProvider.MINIMUM)
    findViewById<Button>(R.id.open_store).setOnClickListener { refresh(Event.STORE_PRESS) }
    findViewById<Button>(R.id.retry_update).setOnClickListener { refresh(Event.RETRY) }
  }

  private fun showActions(offerStore: Boolean, event: Event) {
    val hint = findViewById<TextView>(R.id.update_hint)
    val again = findViewById<Button>(R.id.retry_update)
    val store = findViewById<Button>(R.id.open_store)
    // The live region announces the first change. A repeated check leaves the text unchanged.
    if (event == Event.RETRY && hint.visibility == View.VISIBLE) {
      @Suppress("DEPRECATION")
      hint.announceForAccessibility(hint.text)
    }
    hint.visibility = if (recovery.showHint) View.VISIBLE else View.GONE
    store.visibility = if (offerStore) View.VISIBLE else View.GONE
    again.setBackgroundResource(if (offerStore) R.drawable.update_secondary else R.drawable.update_primary)
    again.setTextColor(getColor(if (offerStore) R.color.update_text else R.color.update_on_primary))
  }
}
