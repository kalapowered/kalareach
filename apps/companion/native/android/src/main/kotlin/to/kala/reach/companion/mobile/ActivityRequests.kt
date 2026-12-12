package to.kala.reach.companion.mobile

/** A local interaction ends with its screen, even if Android later sends a result. */
class ScreenRequest<H : Any, T>(val host: H, private val cancelled: T, private val reply: (T) -> Unit) {
    private var finished = false

    fun finish(current: H?, answer: T) {
        if (finished) return
        finished = true
        reply(if (current === host) answer else cancelled)
    }

    fun destroyed(screen: H) {
        if (screen === host) finish(null, cancelled)
    }
}

/** The permission result can precede onResume. An empty result means interruption. */
class CameraPermission {
    enum class Action { WAIT, CANCEL, DENIED, SCAN }

    private var pending = Action.WAIT

    fun answered(grant: Boolean?) {
        pending = when (grant) {
            null -> Action.CANCEL
            false -> Action.DENIED
            true -> Action.SCAN
        }
    }

    fun take(resumed: Boolean, granted: Boolean): Action {
        if (!resumed) return Action.WAIT
        val action = pending
        pending = Action.WAIT
        return if (action == Action.SCAN && !granted) Action.CANCEL else action
    }
}

/** A launch survives recreation. Each registry owns only its own callback. */
class AuthTabResult<H : Any, R>(
    val attempt: String,
    val key: String,
    private val reply: (R) -> Unit,
) {
    private var host: H? = null
    private var unregister: (() -> Unit)? = null
    private var finished = false

    fun bind(screen: H, register: (String, (R) -> Unit) -> (() -> Unit)) {
        if (finished || host === screen) return
        detach()
        host = screen
        val remove = register(key) { result ->
            if (!finished && host === screen) {
                cancel()
                reply(result)
            }
        }
        // Android can deliver a restored result before register returns its launcher.
        if (finished || host !== screen) remove() else unregister = remove
    }

    fun destroyed(screen: H) {
        if (host === screen) detach()
    }

    fun cancel() {
        finished = true
        detach()
    }

    private fun detach() {
        host = null
        unregister?.invoke()
        unregister = null
    }
}
