package to.kala.reach.companion.mobile

import java.util.WeakHashMap

/** Only unassigned presses and their original deadline can outlive an activity. */
class PendingBack {
    private var count = 0
    val waiting: Boolean get() = count != 0
    var deadline = 0L
        private set

    fun press(now: Long) {
        if (!waiting) deadline = now + 10_000
        if (count < 8) count++
    }

    fun take(): Int = count.also { count = 0 }
}

/** A proxy belongs to one injected object. A late opening alone cannot replace a live page. */
class BackDelivery<T : Any> {
    class Opening<T>(val sender: T) {
        internal var probed = false
    }

    private val seen = WeakHashMap<T, Boolean>()
    var candidate: Opening<T>? = null
        private set
    var current: T? = null
        private set

    fun opening(sender: T): Opening<T>? {
        if (seen.put(sender, true) != null) return null
        return Opening(sender).also { candidate = it }
    }

    fun probe(opening: Opening<T>): Boolean {
        if (candidate !== opening || opening.probed) return false
        opening.probed = true
        return true
    }

    fun suspendProbe() {
        candidate = candidate?.let { Opening(it.sender) }
    }

    fun ready(sender: T): Boolean {
        val opening = candidate ?: return false
        if (opening.sender !== sender || !opening.probed) return false
        current = sender
        candidate = null
        return true
    }

    companion object {
        const val ORIGIN = "http://tauri.localhost"

        fun accepts(origin: String, mainFrame: Boolean, message: String?): Boolean =
            origin == ORIGIN && mainFrame && (message == "opening" || message == "ready" || message == "present")
    }
}
