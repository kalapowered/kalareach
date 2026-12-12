package to.kala.reach.platform

import android.app.Activity
import android.content.Intent
import to.kala.reach.companion.mobile.NotificationRoute

fun Intent.requestsAttention(): Boolean = try {
    action == Intent.ACTION_MAIN && data == null &&
        getStringExtra(NotificationRoute.EXTRA) == NotificationRoute.ATTENTION
} catch (_: RuntimeException) {
    false
}

fun Intent.takeAttention(): String? {
    val accepted = requestsAttention()
    try {
        removeExtra(NotificationRoute.EXTRA)
    } catch (_: RuntimeException) {
        // A malformed parcel can prevent even removal. Keep the browser URI.
        replaceExtras(null as android.os.Bundle?)
        return null
    }
    return if (accepted) NotificationRoute.ATTENTION else null
}

// Keep one pending tap on the current window. A browser result must not replace it.
fun Activity.rememberAttention(incoming: Intent) {
    val route = incoming.takeAttention() ?: return
    setIntent(Intent(Intent.ACTION_MAIN).setComponent(componentName).putExtra(NotificationRoute.EXTRA, route))
}
