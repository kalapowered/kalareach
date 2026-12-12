package to.kala.reach

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.net.Uri
import android.os.Bundle
import android.view.View
import android.widget.Button
import android.widget.TextView
import to.kala.reach.companion.mobile.NotificationRoute
import to.kala.reach.companion.mobile.WebViewProvider

// The factory can choose a different class after a provider update or a process restart.
internal const val UPDATE_STATE = "to.kala.reach.webview.update"

internal fun Intent.requestsAttention(): Boolean = try {
  action == Intent.ACTION_MAIN && data == null &&
    getStringExtra(NotificationRoute.EXTRA) == NotificationRoute.ATTENTION
} catch (_: RuntimeException) {
  false
}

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
    attention = savedInstanceState?.getBoolean(UPDATE_STATE) ?: intent.requestsAttention()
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

  private fun showUpdate(provider: WebViewProvider, tried: Boolean = false) {
    setContentView(R.layout.webview_update)
    val help = findViewById<TextView>(R.id.update_help)
    val store = findViewById<Button>(R.id.open_store)
    help.text = getString(R.string.webview_help, WebViewProvider.MINIMUM)
    fun noStore() {
      storeUnavailable = true
      store.visibility = View.GONE
      help.setText(R.string.webview_system_update)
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
    if (tried) help.text = getString(R.string.webview_retry, help.text)
    findViewById<Button>(R.id.retry_update).setOnClickListener { retry() }
  }
}
