// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A web page that a program wrote, as it looks. It is shown, not run: no scripts, no way into this
// phone's files or ports, nothing fetched from anywhere, so that nobody learns that it was opened,
// and a link that is tapped opens outside.

package to.kala.reach.ui.files

import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Color
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.viewinterop.AndroidView
import java.io.ByteArrayInputStream
import to.kala.reach.R
import to.kala.reach.design.Type
import to.kala.reach.ui.web.fillsItsPlace

private val OUTSIDE = setOf("http", "https", "mailto")
/** What the page brings with it. */
private val INSIDE = setOf("about", "data")

/** Only what is written into the page itself is drawn, and nothing is looked up ahead. */
private const val SHUT = """<meta http-equiv="x-dns-prefetch-control" content="off">""" +
    """<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; media-src data:; """ +
    """font-src data:; style-src 'unsafe-inline' data:; base-uri 'none'; form-action 'none'">"""

/**
 * The elements that reach outside before the policy is asked: a connection made ahead, or a page of
 * their own. Their names stop meaning anything.
 */
private val REACHING = Regex("<(/?)(?=(?:link|i?frame|object|embed|portal|fencedframe)(?![a-z-]))", RegexOption.IGNORE_CASE)

/**
 * The two of them that have no end. They are taken out whole: under another name each would hold
 * what follows it, and the page would look different.
 */
private val ALONE = Regex("""<(?:link|embed)(?![a-z-])(?:"[^"]*"|'[^']*'|[^>"'])*+>""", RegexOption.IGNORE_CASE)

/**
 * Where the policy goes: after the doctype, as before it the page would be an old-fashioned one.
 * What may stand before a doctype is read here as a browser reads it, comment by comment.
 */
private fun afterDoctype(html: String): Int {
    val start = if (html.startsWith('\uFEFF')) 1 else 0
    var at = start
    while (true) {
        while (at < html.length && html[at].isWhitespace()) at++
        if (html.startsWith("<!doctype", at, ignoreCase = true)) {
            val end = html.indexOf('>', at)
            return if (end < 0) start else end + 1
        }
        val end = when {
            html.startsWith("<!--", at) ->
                // "<!-->" and "<!--->" are whole comments.
                listOf("-->" to at + 2, "--!>" to at + 4).mapNotNull { (mark, from) ->
                    html.indexOf(mark, from).takeIf { it >= 0 }?.plus(mark.length)
                }.minOrNull()
            html.startsWith("<!", at) || html.startsWith("<?", at) -> html.indexOf('>', at).takeIf { it >= 0 }?.plus(1)
            else -> null
        } ?: return start
        at = end
    }
}

internal fun shut(html: String): String {
    // What is left of them after the first pass, such as one tag written inside another, is renamed.
    val page = REACHING.replace(ALONE.replace(html, ""), "<$1x-")
    val after = afterDoctype(page)
    return page.substring(0, after) + SHUT + page.substring(after)
}

/** Data in a script's clothes draws nothing. */
private val SCRIPT = Regex("<script(?![a-z-])(?![^>]*json)", RegexOption.IGNORE_CASE)

internal fun hasScript(html: String) = SCRIPT.containsMatchIn(html)

@Composable
fun PageView(html: String) {
    // The page's process was stopped, as to free memory. Left alone, the system ends the app with it.
    var lost by remember(html) { mutableStateOf(false) }
    if (lost) {
        Box(Modifier.fillMaxSize(), Alignment.Center) {
            Text(stringResource(R.string.page_not_shown), style = Type.body, textAlign = TextAlign.Center)
        }
        return
    }
    AndroidView(
        factory = { context ->
            WebView(context).apply {
                fillsItsPlace()
                settings.javaScriptEnabled = false
                settings.allowFileAccess = false
                settings.allowContentAccess = false
                settings.blockNetworkLoads = true
                // A page that says nothing about phones is shown whole, as a browser shows it.
                settings.useWideViewPort = true
                settings.loadWithOverviewMode = true
                settings.builtInZoomControls = true
                settings.displayZoomControls = false
                // What a page leaves unpainted is white, or its black words would stand on a dark ground.
                setBackgroundColor(Color.WHITE)
                webViewClient = object : WebViewClient() {
                    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                        // A place on the same page.
                        if (request.url.scheme == "about") return false
                        // Nothing opens by itself, as a page that sends its reader on would.
                        if (request.hasGesture() && request.url.scheme in OUTSIDE) {
                            try {
                                context.startActivity(Intent(Intent.ACTION_VIEW, request.url))
                            } catch (_: ActivityNotFoundException) {
                            }
                        }
                        return true
                    }

                    override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                        lost = true
                        return true
                    }

                    // A form is sent by a load that the method above never sees.
                    override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
                        if (request.url.scheme in INSIDE) return null
                        // "No content" leaves the page that is shown where it is.
                        val nothing = ByteArrayInputStream(ByteArray(0))
                        return WebResourceResponse("text/plain", "utf-8", 204, "No Content", emptyMap(), nothing)
                    }
                }
                loadDataWithBaseURL("about:blank", shut(html), "text/html", "utf-8", null)
            }
        },
        modifier = Modifier.fillMaxSize().clipToBounds().testTag("page"),
        onRelease = { it.destroy() },
    )
}
