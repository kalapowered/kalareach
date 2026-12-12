package to.kala.reach

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import to.kala.reach.companion.mobile.BackDelivery
import to.kala.reach.companion.mobile.PendingBack

internal class StartupBack(
  private val activity: ComponentActivity,
  private val pending: PendingBack,
) : OnBackPressedCallback(true), DefaultLifecycleObserver {
  private val dispatcher = activity.onBackPressedDispatcher
  private val handler = Handler(Looper.getMainLooper())
  private var view: WebView? = null
  private var delivery = BackDelivery<JavaScriptReplyProxy>()
  private var unavailable = false
  private var checking: JavaScriptReplyProxy? = null
  private var waitingFor: JavaScriptReplyProxy? = null
  private val timeout = Runnable { drain() }

  fun install() {
    remove()
    dispatcher.addCallback(activity, this)
    activity.lifecycle.addObserver(this)
  }

  fun attach(web: WebView) {
    // Stay above AppPlugin, including when this activity replaces one that never got a view.
    remove()
    dispatcher.addCallback(activity, this)
    detach()
    unavailable = !WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)
    if (unavailable) {
      drain()
      return
    }
    view = web
    WebViewCompat.addWebMessageListener(web, "krBackState", setOf(BackDelivery.ORIGIN)) {
        source, message, origin, mainFrame, sender ->
      if (source !== view || message.type != WebMessageCompat.TYPE_STRING || !message.ports.isNullOrEmpty()) {
        return@addWebMessageListener
      }
      val word = message.data
      if (!BackDelivery.accepts(origin.toString(), mainFrame, word)) return@addWebMessageListener
      when (word) {
        "opening" -> {
          delivery.opening(sender) ?: return@addWebMessageListener
          if (pending.waiting && checking == null && waitingFor == null) waitingFor = sender
          if (active()) probe()
        }
        "ready" -> {
          if (!active() || !delivery.ready(sender)) return@addWebMessageListener
          // Only presses that arrived for this opening can follow it to the new document.
          if (pending.waiting && waitingFor !== sender) clearPresses()
          checking = null
          drain()
        }
        "present" -> {
          if (!active() || sender !== checking || sender !== delivery.current) return@addWebMessageListener
          if (expired()) {
            drain()
            return@addWebMessageListener
          }
          val presses = clearPresses()
          // The proxy cannot report receipt. Never retry a dispatch.
          repeat(presses) { sender.postMessage("back") }
        }
      }
    }
  }

  private fun probe() {
    val web = view ?: return
    val opening = delivery.candidate ?: return
    web.postVisualStateCallback(0, object : WebView.VisualStateCallback() {
      override fun onComplete(requestId: Long) {
        if (web === view && active() && delivery.probe(opening)) opening.sender.postMessage("probe")
      }
    })
  }

  override fun handleOnBackPressed() {
    if (!activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) || activity.isFinishing) return
    if (!pending.waiting) waitingFor = delivery.candidate?.sender
    pending.press(SystemClock.elapsedRealtime())
    drain()
  }

  private fun active() = activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED) &&
    !activity.isFinishing && !activity.isChangingConfigurations

  private fun expired() = SystemClock.elapsedRealtime() >= pending.deadline

  private fun drain() {
    if (!active() || !pending.waiting) return
    if (unavailable || expired()) {
      clearPresses()
      activity.moveTaskToBack(true)
      return
    }
    handler.removeCallbacks(timeout)
    handler.postDelayed(timeout, pending.deadline - SystemClock.elapsedRealtime())
    val sender = delivery.current ?: return
    if (checking == null) {
      checking = sender
      sender.postMessage("check")
    }
  }

  private fun clearPresses(): Int {
    handler.removeCallbacks(timeout)
    checking = null
    waitingFor = null
    return pending.take()
  }

  override fun onResume(owner: LifecycleOwner) {
    probe()
    drain()
  }

  override fun onPause(owner: LifecycleOwner) {
    handler.removeCallbacks(timeout)
    delivery.suspendProbe()
    if (checking != null) clearPresses()
  }

  override fun onStop(owner: LifecycleOwner) {
    if (!activity.isChangingConfigurations || delivery.candidate != null) clearPresses()
  }

  private fun detach() {
    val old = view
    view = null
    if (old != null) {
      if (delivery.current != null || delivery.candidate != null) clearPresses()
      WebViewCompat.removeWebMessageListener(old, "krBackState")
    }
    delivery = BackDelivery()
  }

  override fun onDestroy(owner: LifecycleOwner) {
    handler.removeCallbacks(timeout)
    detach()
    remove()
  }
}
