// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The account as the app holds it, and what rises by itself when something new is on it.

package to.kala.reach.model

import uniffi.kr_core.AccountCard
import uniffi.kr_core.AccountDevice

/** What a comparison of numbers is for. */
sealed interface JoinKind {
    data class Computer(val device: AccountDevice) : JoinKind
    data class NewPhone(val device: AccountDevice) : JoinKind

    /** This phone waits for another one to let it in. */
    data object Waiting : JoinKind
}

/** [offered]: it rose by itself, so it asks before it does anything. */
data class JoinRequest(val kind: JoinKind, val offered: Boolean = false)

val AppModel.signedIn get() = account.email != null

/** The computers of the account that this phone doesn't have yet. */
val AppModel.newComputers get() = account.devices.filter { it.computer && !it.here }

/** Whether another phone of the account was there first, and can let this one in. */
val AccountCard.hasOlderPhone
    get() = devices.any { !it.computer && it.signedIn && !it.here && !it.newer }
val AppModel.hasOlderPhone get() = account.hasOlderPhone

/** A computer or a newer phone that joined rises by itself, once. */
fun AppModel.offerIfNew() {
    if (join != null || accountShown) return
    val device = account.devices.firstOrNull {
        !it.here && (it.computer || it.newer) && it.id !in prefs.declined && it.id !in offeredNow
    } ?: return
    offeredNow += device.id
    join = JoinRequest(if (device.computer) JoinKind.Computer(device) else JoinKind.NewPhone(device), offered = true)
}

/** What was put aside stays on the account page. */
fun AppModel.decline(device: String) {
    prefs.declined += device
}

/** Notifications are offered after signing in too: that is how a new computer says it is there. */
fun AppModel.accountClosed() {
    accountShown = false
    if (signedIn && !prefs.askedNotifications) offerNotifications = true
    offerIfNew()
}
