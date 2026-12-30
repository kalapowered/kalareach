// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the pages of a web app store (cookies, local storage, service workers) belongs to the machine
// they came from. Every machine serves its pages as "localhost", so without this one machine's pages
// would read what another's left.

package to.kala.reach.model

import android.annotation.SuppressLint
import android.webkit.WebView
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import uniffi.kr_core.webStore

object WebStores {
    /** The view that last took each machine's store. */
    private val latest = mutableMapOf<String, WebView>()

    /**
     * Whether this phone's web view can keep one machine's pages apart from another's. An old one has
     * one store for all of them, and nothing it offers takes a service worker out of it, so no page
     * is opened in it.
     */
    fun separate() = WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)

    /**
     * Gives [view] the store of [machine]. Before anything else is done with the view, and only where
     * [separate] holds.
     */
    @SuppressLint("RequiresFeature")
    fun use(view: WebView, machine: String, prefs: Prefs) {
        val name = webStore(machine)
        val profile = ProfileStore.getInstance().getOrCreateProfile(name)
        WebViewCompat.setProfile(view, name)
        latest[name] = view
        profile.serviceWorkerController.serviceWorkerWebSettings.blockNetworkLoads = false
        prefs.webMachines += machine
    }

    /**
     * Before [view] is taken apart: nothing more of its pages goes out, nor of the service workers
     * that outlive them, until the machine's pages are shown again.
     */
    @SuppressLint("RequiresFeature")
    fun hush(view: WebView) {
        view.settings.blockNetworkLoads = true
        val profile = WebViewCompat.getProfile(view)
        // A newer view of the same machine may already show: its workers go on.
        if (latest[profile.name] !== view) return
        latest -= profile.name
        profile.serviceWorkerController.serviceWorkerWebSettings.blockNetworkLoads = true
    }

    /** Removes what was stored by machines that this phone no longer knows. */
    @SuppressLint("RequiresFeature")
    fun keepOnly(machines: Set<String>, prefs: Prefs) {
        val gone = prefs.webMachines - machines
        // Asking about profiles starts the web view, which nothing else may need.
        if (gone.isEmpty() || !separate()) return
        val store = ProfileStore.getInstance()
        // A profile that a page still has open can't go yet; the next look tries again.
        prefs.webMachines -= gone.filter { runCatching { store.deleteProfile(webStore(it)) }.isSuccess }.toSet()
    }
}
