package to.kala.reach.companion.mobile

/** Each decision uses the provider selected at that moment. Only a store press can leave the app. */
class WebViewRecovery(hint: Boolean = false, failedListing: String? = null) {
    enum class Event { DISPLAY, RETURN, INTENT, RETRY, STORE_PRESS, STORE_FAILED }
    enum class Action { OFFER_STORE, SETTINGS, OPEN_STORE, START, IGNORE }

    var showHint = hint
        private set
    var failedPackage = failedListing
        private set
    private var starting = false

    fun check(provider: WebViewProvider, event: Event): Action {
        if (starting) return Action.IGNORE
        // A new window must never start another one just because two provider reads disagree.
        if (provider.supported && event != Event.DISPLAY) {
            starting = true
            return Action.START
        }
        val id = provider.packageId
        if (event == Event.RETURN || failedPackage != id) failedPackage = null
        if (event == Event.STORE_FAILED) failedPackage = id
        val canOffer = id != null && !provider.supported && failedPackage == null
        if (event == Event.RETRY || !canOffer) showHint = true
        if (!canOffer) return Action.SETTINGS
        return if (event == Event.STORE_PRESS) Action.OPEN_STORE else Action.OFFER_STORE
    }
}
