// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A web page that a program wrote, as it looks. It is shown, not run: no scripts, no way into this
// phone's files or ports, and a link that is tapped opens outside.

package to.kala.reach.ui.files

import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Color
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.viewinterop.AndroidView
import java.io.ByteArrayInputStream

private val OUTSIDE = setOf("http", "https", "mailto")
private val THIS_PHONE = setOf("localhost", "127.0.0.1", "[::1]")

@Composable
fun PageView(html: String) {
    AndroidView(
        factory = { context ->
            WebView(context).apply {
                settings.javaScriptEnabled = false
                settings.allowFileAccess = false
                settings.allowContentAccess = false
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

                    // A form is sent by a load that the method above never sees.
                    override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
                        val url = request.url
                        val leaves = request.isForMainFrame && url.scheme != "about" && url.scheme != "data"
                        if (!leaves && url.host !in THIS_PHONE) return null
                        // "No content" leaves the page that is shown where it is.
                        val nothing = ByteArrayInputStream(ByteArray(0))
                        return WebResourceResponse("text/plain", "utf-8", 204, "No Content", emptyMap(), nothing)
                    }
                }
                loadDataWithBaseURL("about:blank", html, "text/html", "utf-8", null)
            }
        },
        modifier = Modifier.fillMaxSize().clipToBounds().testTag("page"),
        onRelease = { it.destroy() },
    )
}
