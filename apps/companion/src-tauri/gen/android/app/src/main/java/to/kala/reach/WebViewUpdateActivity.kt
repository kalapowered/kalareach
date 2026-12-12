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
import android.view.View
import android.widget.Button
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import to.kala.reach.companion.mobile.NotificationRoute
import to.kala.reach.companion.mobile.WebViewProvider
import to.kala.reach.platform.requestsAttention

// The factory can choose a different class after a provider update or a process restart.
internal const val UPDATE_STATE = "to.kala.reach.webview.update"
internal const val MAIN_ATTENTION = "to.kala.reach.webview.returned"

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
  private var starting = false
  private var storeUnavailable = false

  override fun onCreate(savedInstanceState: Bundle?) {
    // Never restore a Tauri window into this native screen.
    super.onCreate(null)
    attention = savedInstanceState.pendingAttention(intent)
    setIntent(freshLaunch(this, attention))
    showUpdate(currentProvider())
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    attention = attention || intent.requestsAttention()
    retry()
  }

  override fun onSaveInstanceState(outState: Bundle) {
    super.onSaveInstanceState(outState)
    outState.putBoolean(UPDATE_STATE, attention)
  }

  override fun onRestoreInstanceState(savedInstanceState: Bundle) {
    super.onRestoreInstanceState(Bundle())
  }

  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    showUpdate(currentProvider())
  }

  private fun retry() {
    val provider = currentProvider()
    if (!provider.supported) {
      showUpdate(provider, tried = true)
      return
    }
    if (starting) return
    starting = true
    // singleTask would otherwise send the old screen its own launch as onNewIntent.
    startActivity(freshLaunch(this, attention).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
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
    val nightMode = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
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
  }

  private fun showUpdate(provider: WebViewProvider, tried: Boolean = false) {
    // Keep the scroll position and keyboard focus when a retry fails.
    if (!tried) showPage()
    val hint = findViewById<TextView>(R.id.update_hint)
    val again = findViewById<Button>(R.id.retry_update)
    val help = findViewById<TextView>(R.id.update_help)
    val store = findViewById<Button>(R.id.open_store)
    help.text = getString(R.string.webview_help, WebViewProvider.MINIMUM)
    fun noStore() {
      storeUnavailable = true
      store.visibility = View.GONE
      hint.visibility = View.VISIBLE
      again.setBackgroundResource(R.drawable.update_primary)
      again.setTextColor(getColor(R.color.update_on_primary))
    }
    if (storeUnavailable || provider.packageId == null) noStore()
    store.setOnClickListener {
      val selected = currentProvider()
      if (selected.supported) {
        retry()
        return@setOnClickListener
      }
      val listing = storeListing(selected)
      if (listing == null) {
        noStore()
        return@setOnClickListener
      }
      try {
        startActivity(listing)
      } catch (_: ActivityNotFoundException) {
        noStore()
      } catch (_: SecurityException) {
        noStore()
      }
    }
    if (tried) hint.visibility = View.VISIBLE
    again.setOnClickListener { retry() }
  }
}
