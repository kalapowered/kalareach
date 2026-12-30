// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A page of a computer's web app may ask for another port of "localhost", such as its API. The web
// view would ask this phone, where any app can listen, and would send it the page's cookies. So the
// web view is told to ask the core's door for every address that means this phone, and the door
// takes each to the computer. The setting holds for every web view of the app: it comes off when
// the screen that set it closes, a little later, so that what a page sends as it goes still ends in
// the door.

package to.kala.reach.model

import android.annotation.SuppressLint
import android.os.Handler
import android.os.Looper
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewFeature
import kotlin.coroutines.resume
import kotlinx.coroutines.suspendCancellableCoroutine
import uniffi.kr_core.WebApp
import uniffi.kr_core.WebProxy

object PhonePorts {
    /** Every name and address by which the web view means the phone it runs on. */
    private val NAMES = listOf(
        "localhost", "*.localhost", "localhost.", "*.localhost.", "127.0.0.0/8", "0.0.0.0",
        "[::1]", "[::]", "::ffff:127.0.0.0/104", "::ffff:0.0.0.0/128",
    )
    private val LOOPBACK = Regex("127(\\.[0-9]{1,3}){3}|::ffff:7f[0-9a-f]{2}:[0-9a-f]{1,4}")
    private const val LINGER_MS = 10_000L

    /** Whether a host, as the web view gives it, is one of them. */
    fun isPhone(host: String): Boolean {
        val name = host.trimEnd('.').lowercase().removeSurrounding("[", "]")
        return name == "localhost" || name.endsWith(".localhost") || LOOPBACK.matches(name) ||
            name in setOf("0.0.0.0", "::", "::1", "::ffff:0:0")
    }

    /** Whether this web view can be told so. */
    fun supported() = WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE) &&
        WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE_REVERSE_BYPASS)

    private var by: WebApp? = null
    private val later = Handler(Looper.getMainLooper())

    /** Sends what the web views ask of this phone to [door]. Only where [supported]. */
    @SuppressLint("RequiresFeature")
    suspend fun use(door: WebApp, proxy: WebProxy) {
        by = door
        val config = ProxyConfig.Builder()
            // Under a name of the door's own, which the web view takes for this phone. It keeps a
            // proxy's password by its address, and would send an earlier door's to this one.
            .addProxyRule("${proxy.realm}.localhost:${proxy.port}")
            // The web view keeps this phone's names from a proxy unless told. Before the names
            // below, which then count for more.
            .removeImplicitRules()
            .apply { NAMES.forEach(::addBypassRule) }
            // Reverse: the names are what goes to the proxy, and all else goes as before.
            .setReverseBypassEnabled(true)
            .build()
        suspendCancellableCoroutine { done ->
            ProxyController.getInstance().setProxyOverride(config, Runnable::run) { done.resume(Unit) }
        }
    }

    /** Closes [door], and takes the setting off unless another screen has set its own meanwhile. */
    @SuppressLint("RequiresFeature")
    fun end(door: WebApp) {
        later.postDelayed({
            if (by !== door) {
                door.stop()
            } else {
                by = null
                ProxyController.getInstance().clearProxyOverride(Runnable::run) { door.stop() }
            }
        }, LINGER_MS)
    }
}
