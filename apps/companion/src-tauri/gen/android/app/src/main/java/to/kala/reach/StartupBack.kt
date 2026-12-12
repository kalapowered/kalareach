package to.kala.reach

import android.os.Handler
import android.os.Looper
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import to.kala.reach.companion.mobile.BackDelivery
import to.kala.reach.companion.mobile.PendingBack

/** Hold Back until both the framework and the current document have their listeners. */
internal class StartupBack(
  private val activity: ComponentActivity,
  private val pending: PendingBack,
) : OnBackPressedCallback(true), DefaultLifecycleObserver {
  private val delivery = BackDelivery()
  private val dispatcher = activity.onBackPressedDispatcher
  private val handler = Handler(Looper.getMainLooper())
  private var view: WebView? = null
  private var timeoutArmed = false
  private val timeout = Runnable {
    timeoutArmed = false
    if (active() && pending.take() > 0) activity.moveTaskToBack(true)
  }

  fun install() {
    remove()
    dispatcher.addCallback(activity, this)
    activity.lifecycle.addObserver(this)
  }

  fun attach(web: WebView) {
    // AppPlugin installs its callback during setup. Stay last in the dispatcher
    // until the page has registered, so the framework cannot delegate to finish().
    remove()
    dispatcher.addCallback(activity, this)
    if (!WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
      delivery.unavailable()
      drain()
      return
    }
    view = web
    WebViewCompat.addWebMessageListener(web, "krBackState", setOf(BackDelivery.ORIGIN)) {
        source, message, origin, mainFrame, sender ->
      if (source !== view || message.type != WebMessageCompat.TYPE_STRING || !message.ports.isNullOrEmpty()) {
        return@addWebMessageListener
      }
      if (!delivery.receive(origin.toString(), mainFrame, sender, message.data)) return@addWebMessageListener
      if (message.data == "gone") {
        cancelTimeout()
        if (!activity.isChangingConfigurations) pending.take()
        isEnabled = true
      }
      drain()
    }
  }

  override fun handleOnBackPressed() {
    pending.press()
    drain()
  }

  private fun active() = activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) &&
    !activity.isFinishing && !activity.isChangingConfigurations

  override fun onResume(owner: LifecycleOwner) = drain()

  private fun drain() {
    if (!active()) return
    when (delivery.state) {
      BackDelivery.State.WAITING -> {
        // A document that never starts cannot tell us its registration failed.
        if (pending.waiting && !timeoutArmed) {
          timeoutArmed = true
          handler.postDelayed(timeout, 10000)
        }
      }
      BackDelivery.State.FAILED -> {
        cancelTimeout()
        if (pending.take() > 0) activity.moveTaskToBack(true)
      }
      BackDelivery.State.READY -> {
        cancelTimeout()
        isEnabled = false
        val presses = pending.take()
        if (presses == 0) return
        if (dispatcher.hasEnabledCallbacks()) repeat(presses) { dispatcher.onBackPressed() }
        else activity.moveTaskToBack(true)
      }
    }
  }

  private fun cancelTimeout() {
    handler.removeCallbacks(timeout)
    timeoutArmed = false
  }

  override fun onStop(owner: LifecycleOwner) {
    cancelTimeout()
    if (!activity.isChangingConfigurations) pending.take()
  }

  override fun onDestroy(owner: LifecycleOwner) {
    cancelTimeout()
    val old = view
    view = null
    if (old != null) WebViewCompat.removeWebMessageListener(old, "krBackState")
    remove()
  }
}
