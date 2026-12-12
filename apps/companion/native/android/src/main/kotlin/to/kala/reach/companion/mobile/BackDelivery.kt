package to.kala.reach.companion.mobile

/** Only this count crosses a configuration change. No page or activity lives in it. */
class PendingBack {
    private var count = 0
    val waiting: Boolean get() = count != 0

    fun press() {
        if (count < 8) count++
    }

    fun take(): Int = count.also { count = 0 }
}

/** One WebView. AndroidX gives each injected JavaScript object its own reply proxy. */
class BackDelivery {
    enum class State { WAITING, READY, FAILED }

    var state = State.WAITING
        private set

    private var page: Any? = null
    private var retired: Any? = null

    fun unavailable() {
        state = State.FAILED
    }

    fun receive(origin: String, mainFrame: Boolean, sender: Any, message: String?): Boolean {
        if (origin != ORIGIN || !mainFrame || sender === retired) return false
        when (message) {
            "opening" -> {
                if (page != null) return false
                page = sender
            }
            "ready", "failed" -> {
                if (sender !== page || state != State.WAITING) return false
                state = if (message == "ready") State.READY else State.FAILED
            }
            "gone" -> {
                if (sender !== page) return false
                retired = page
                page = null
                state = State.WAITING
            }
            else -> return false
        }
        return true
    }

    companion object {
        const val ORIGIN = "http://tauri.localhost"
    }
}
