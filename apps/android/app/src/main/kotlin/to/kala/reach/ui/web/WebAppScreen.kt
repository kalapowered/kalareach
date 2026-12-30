// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A web app that runs on one of the person's machines, shown here. The core's door is reachable on
// the phone only while this screen is open, and every localhost port that the page asks for is the
// machine's ([PhonePorts]).

package to.kala.reach.ui.web

import android.annotation.SuppressLint
import android.graphics.Bitmap
import android.view.ViewGroup
import android.webkit.HttpAuthHandler
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.PhonePorts
import to.kala.reach.model.WebStores
import uniffi.kr_core.WebApp
import java.util.concurrent.atomic.AtomicReference
import kotlin.coroutines.cancellation.CancellationException

/** One page that the web view asked for. No address when it sent a form, which must not go twice. */
private class Asked(val page: String?)

private fun asked(request: WebResourceRequest) = Asked(request.url.toString().takeIf { request.method == "GET" })

/**
 * Compose gives a view without layout sizes "as high as its content", and a web view then tells the
 * page that it is no height at all: what is 100vh high, as nearly every page has, collapses.
 */
internal fun WebView.fillsItsPlace() {
    layoutParams = ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
}

/** Asks for a page once more. The shown address with a `#` would only scroll, so it is reloaded. */
private fun WebView.loadAgain(page: String) {
    if ('#' in page && url?.substringBefore('#') == page.substringBefore('#')) reload() else loadUrl(page)
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
fun WebAppScreen(model: AppModel, machine: String, port: Int, path: String) {
    val p = kala
    var app by remember { mutableStateOf<WebApp?>(null) }
    var failed by remember { mutableStateOf<String?>(null) }
    var attempt by remember { mutableStateOf(0) }
    var view by remember { mutableStateOf<WebView?>(null) }
    var address by remember { mutableStateOf("localhost:$port" + path.substringBefore('?').takeIf { it != "/" }.orEmpty()) }
    var loading by remember { mutableStateOf(true) }
    var canGoBack by remember { mutableStateOf(false) }
    // What the web view last asked for as its page. Set off the main thread too.
    val asked = remember { AtomicReference<Asked?>() }
    var loadedAgain by remember { mutableStateOf<String?>(null) }
    val name = model.card(machine)?.machine?.name.orEmpty()

    val oldView = stringResource(R.string.update_web_view)
    val cutShort = stringResource(R.string.page_cut_short)
    val portTaken = stringResource(R.string.page_port_taken)
    // The door is open on the phone only as long as this screen shows it. One coroutine has it from
    // start to end, so that it is closed however the screen goes.
    LaunchedEffect(machine, port, attempt) {
        failed = null
        if (!WebStores.separate() || !PhonePorts.supported()) {
            failed = oldView
            return@LaunchedEffect
        }
        var door: WebApp? = null
        try {
            val open = model.core.openWebApp(machine, port.toUShort())
            door = open
            // Before any page is asked for.
            PhonePorts.use(open, open.proxy(path))
            app = open
            // A page that was loading when the connection broke is loaded again, once.
            while (open.cut()) {
                // A tapped link counts from the tap, before the web view says that its page started.
                if (!loading && view?.progress == 100) continue
                val last = asked.get()
                val page = last?.page ?: continue
                val shown = view?.url
                val again = page != loadedAgain && open.back()
                // Nothing over a page that the person went on to meanwhile.
                if (asked.get() !== last || view?.url != shown || failed != null) continue
                if (!again) {
                    failed = cutShort
                    app = null
                    return@LaunchedEffect
                }
                loadedAgain = page
                view?.loadAgain(page)
            }
            // The core closed the door: something else on the phone has its port now.
            failed = portTaken
            app = null
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            failed = model.words(e)
        } finally {
            door?.let { PhonePorts.end(it) }
        }
    }
    BackHandler(canGoBack) { view?.goBack() }
    fun again() {
        app = null
        view = null
        canGoBack = false
        loading = true
        loadedAgain = null
        attempt++
    }

    Column(Modifier.fillMaxSize().background(p.ground).statusBarsPadding().navigationBarsPadding().imePadding()) {
        Row(Modifier.fillMaxWidth().padding(horizontal = Space.xxs), verticalAlignment = Alignment.CenterVertically) {
            IconAction(Icons.Rounded.Close, stringResource(R.string.close), { model.go(Go.Back) })
            Column(
                Modifier.weight(1f).heightIn(min = 40.dp).clip(RoundedCornerShape(20.dp)).background(p.fill)
                    .padding(horizontal = Space.m, vertical = 4.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Text(address, style = Type.monoSmall, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.testTag("address"))
                Text(stringResource(R.string.on_machine, name), style = Type.caption, color = p.inkThird, maxLines = 1)
            }
            IconAction(
                Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.back_one_page), { view?.goBack() },
                enabled = canGoBack, tint = if (canGoBack) p.ink else p.line,
            )
            IconAction(Icons.Rounded.Refresh, stringResource(R.string.reload), {
                loadedAgain = null
                if (failed != null) again() else view?.reload()
            })
        }
        if (loading && failed == null) LinearProgressIndicator(Modifier.fillMaxWidth(), color = p.sageText, trackColor = p.fill)
        Box(Modifier.weight(1f).fillMaxWidth()) {
            val problem = failed
            val open = app
            if (problem != null) {
                Column(
                    Modifier.fillMaxSize().padding(Space.xl),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.Center,
                ) {
                    Text(problem, style = Type.body, textAlign = TextAlign.Center)
                    KalaButton(stringResource(R.string.try_again), ::again, Modifier.padding(top = Space.m), height = 48.dp)
                }
            } else if (open != null) {
                AndroidView(
                    factory = { context ->
                        WebView(context).apply {
                            fillsItsPlace()
                            val proxy = open.proxy(path)
                            WebStores.use(this, machine, model.prefs)
                            settings.javaScriptEnabled = true
                            settings.domStorageEnabled = true
                            settings.useWideViewPort = true
                            settings.loadWithOverviewMode = true
                            settings.builtInZoomControls = true
                            settings.displayZoomControls = false
                            webViewClient = object : WebViewClient() {
                                override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                                    // Pages only: no file, content, intent or app address, whatever its host.
                                    if (request.url.scheme !in setOf("http", "https")) return true
                                    if (PhonePorts.isPhone(request.url.host.orEmpty())) {
                                        // Only a chain's first address is intercepted.
                                        if (request.isRedirect && request.isForMainFrame) asked.set(asked(request))
                                        return false
                                    }
                                    // Elsewhere is for the browser, when the person asked to go there.
                                    if (request.hasGesture()) model.openWeb(request.url.toString())
                                    return true
                                }

                                // The page's process crashed or was stopped to free memory. Left
                                // alone, the system would end the app with it.
                                override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                                    failed = context.getString(R.string.page_didnt_load)
                                    app = null
                                    return true
                                }

                                // The door asks who this is, under a name that only it knows. Anything
                                // else that asks for a name and a password gets none, as before.
                                override fun onReceivedHttpAuthRequest(view: WebView, handler: HttpAuthHandler, host: String, realm: String) {
                                    if (realm == proxy.realm) handler.proceed(proxy.name, proxy.password) else handler.cancel()
                                }

                                override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
                                    if (request.isForMainFrame) asked.set(asked(request))
                                    return null
                                }

                                override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
                                    loading = true
                                }

                                override fun onPageFinished(view: WebView, url: String) {
                                    loading = false
                                    // Also said of a load that gave way to a newer one, which is under way.
                                    if (view.progress == 100) loadedAgain = null
                                }

                                override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) {
                                    canGoBack = view.canGoBack()
                                    val shown = android.net.Uri.parse(url)
                                    val at = shown.authority?.substringAfterLast('@') ?: "localhost:$port"
                                    address = at + (shown.path.orEmpty().takeIf { it != "/" }.orEmpty())
                                }

                                override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
                                    if (request.isForMainFrame) failed = context.getString(R.string.page_didnt_load)
                                }
                            }
                            view = this
                            loadUrl(proxy.first)
                        }
                    },
                    onRelease = {
                        WebStores.hush(it)
                        it.destroy()
                    },
                    modifier = Modifier.fillMaxSize().testTag("web"),
                )
            }
        }
    }
}
