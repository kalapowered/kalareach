package to.kala.reach.companion.mobile

/** Only the system's selected provider can supply the WebView for this process. */
class WebViewProvider(packageName: String?, versionName: String?) {
    val packageId = packageName?.takeIf { PACKAGE.matches(it) }
    val supported = packageId != null && versionName != null && VERSION.matches(versionName) &&
        (versionName.substringBefore('.').toIntOrNull() ?: 0) >= MINIMUM

    companion object {
        const val MINIMUM = 120
        private val PACKAGE = Regex("[A-Za-z][A-Za-z0-9_]*(?:[.][A-Za-z][A-Za-z0-9_]*)+")
        private val VERSION = Regex("[0-9]+(?:[.][0-9]+)*")
    }
}
