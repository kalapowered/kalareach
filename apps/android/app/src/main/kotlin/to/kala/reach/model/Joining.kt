// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The account as the app holds it, and what rises by itself when something new is on it.

package to.kala.reach.model

import uniffi.kr_core.AccountCard
import uniffi.kr_core.AccountDevice
import uniffi.kr_core.MachineLink

/** What a comparison of numbers is for. */
sealed interface JoinKind {
    data class Computer(val device: AccountDevice) : JoinKind
    data class NewPhone(val device: AccountDevice) : JoinKind

    /** This phone waits for another one to let it in. */
    data object Waiting : JoinKind

    /** Another one let this phone in, and Done is still to be tapped. */
    data object LetIn : JoinKind
}

/** [offered]: it rose by itself. */
data class JoinRequest(val kind: JoinKind, val offered: Boolean = false) {
    /** A computer that rose by itself asks before it does anything. */
    val asksFirst get() = offered && kind is JoinKind.Computer
}

val AppModel.signedIn get() = account.email != null

/** The computers of the account that this phone doesn't have yet. */
val AppModel.newComputers get() = account.devices.filter { it.computer && !it.here }

/** A computer that took this phone off and is still on the account has one row: the account's. */
fun AppModel.tookThisPhoneOff(computer: String) =
    machines.any { it.machine.id == computer && it.link == MachineLink.Removed }
val AppModel.shownMachines
    get() = machines.filterNot { card ->
        card.link == MachineLink.Removed && newComputers.any { it.id == card.machine.id }
    }

/** Whether another phone of the account was there first, and can let this one in. */
val AccountCard.hasOlderPhone
    get() = devices.any { !it.computer && it.signedIn && !it.here && !it.newer }
val AppModel.hasOlderPhone get() = account.hasOlderPhone

/** A computer or a newer phone that joined rises by itself, once. */
fun AppModel.offerIfNew() {
    join?.let { shown ->
        // A pairing that was still being checked turned out to have worked: nothing is left to offer.
        val kind = shown.kind
        if (shown.offered && shown != started && kind is JoinKind.Computer &&
            account.devices.any { it.id == kind.device.id && it.here }
        ) join = null
        return
    }
    // Before anything else: nothing that came with it is used until this is answered.
    if (account.letIn != null) {
        join = JoinRequest(JoinKind.LetIn)
        return
    }
    if (accountShown) return
    // Found out while nobody was looking: it can't wait for somebody to open the account page.
    if (account.warning != null && !warned && openedAsk == null) {
        warned = true
        go(Go.Account)
        return
    }
    val new = account.devices.filter {
        !it.here && (it.computer || (it.newer && it.getsInto.isEmpty())) && !it.heldBack &&
            it.id !in prefs.declined && it.id !in offeredNow &&
            // Somebody took this phone off it: adding it again is for the person to start.
            !tookThisPhoneOff(it.id)
    }
    // A phone that waits comes before a computer, which can wait.
    val device = new.firstOrNull { !it.computer } ?: new.firstOrNull() ?: return
    offeredNow += device.id
    join = JoinRequest(if (device.computer) JoinKind.Computer(device) else JoinKind.NewPhone(device), offered = true)
}

/** A tap on the notice of a new phone asks for its card again, if it was put away. */
fun AppModel.askAgain() {
    offeredNow -= account.devices.filter { !it.computer }.map { it.id }.toSet()
}

/** What was put aside stays on the account page. */
fun AppModel.decline(device: String) {
    prefs.declined += device
}

/**
 * Its rows showed every computer that can be added, so none of these rises by itself any more.
 * Notifications are offered after signing in too: that is how a new computer says it is there.
 */
fun AppModel.accountClosed() {
    prefs.declined += newComputers.map { it.id }
    accountShown = false
    if (signedIn && !prefs.askedNotifications) offerNotifications = true
    offerIfNew()
}
