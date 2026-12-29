// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the pages of a web app store (cookies, local storage, service workers) belongs to the machine
// they came from. Every machine serves its pages as "localhost", so without this one machine's pages
// would read what another's left.

package to.kala.reach.model

import android.content.Context
import android.webkit.CookieManager
import android.webkit.WebStorage
import android.webkit.WebView
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import uniffi.kr_core.webStore

object WebStores {
    private fun separate() = WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)

    /** Gives [view] the store of [machine]. Before anything else is done with the view. */
    fun use(view: WebView, machine: String, prefs: Prefs) {
        if (separate()) {
            val name = webStore(machine)
            ProfileStore.getInstance().getOrCreateProfile(name)
            WebViewCompat.setProfile(view, name)
            prefs.webMachines += machine
        } else {
            // An old web view has one store for all machines: it is empty before a page opens, and
            // again when it closes.
            empty(view)
            prefs.webMachines = setOf(machine)
        }
    }

    /** The page in [view] is being closed. */
    fun leave(view: WebView, prefs: Prefs) {
        if (separate()) return
        empty(view)
        prefs.webMachines = emptySet()
    }

    /** At the start of the app: what a page left behind in a process that ended with it open. */
    fun clearLeft(context: Context, prefs: Prefs) {
        // A web view is only started where something may be left in the one store.
        if (prefs.webMachines.isEmpty() || separate()) return
        WebView(context).apply {
            empty(this)
            destroy()
        }
        prefs.webMachines = emptySet()
    }

    private fun empty(view: WebView) {
        // A view whose page crashed may refuse; the cookies and storage go all the same.
        runCatching { view.clearCache(true) }
        CookieManager.getInstance().removeAllCookies(null)
        WebStorage.getInstance().deleteAllData()
    }

    /** Removes what was stored by machines that this phone no longer knows. */
    fun keepOnly(machines: Set<String>, prefs: Prefs) {
        val gone = prefs.webMachines - machines
        // Asking about profiles starts the web view, which nothing else may need.
        if (gone.isEmpty() || !separate()) return
        val store = ProfileStore.getInstance()
        // A profile that a page still has open can't go yet; the next look tries again.
        prefs.webMachines -= gone.filter { runCatching { store.deleteProfile(webStore(it)) }.isSuccess }.toSet()
    }
}
