// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The account as the app holds it, and what rises by itself when something new is on it.

import Foundation

extension AccountDevice: Identifiable {}

/// What a comparison of numbers is for.
struct JoinRequest: Identifiable, Equatable {
    enum Kind: Equatable {
        case computer(AccountDevice), phone(AccountDevice)
        /// This phone waits for another one to let it in.
        case waiting
        /// Another one let this phone in, and Done is still to be tapped.
        case letIn
    }
    let id = UUID()
    let kind: Kind
    /// It rose by itself.
    var offered = false

    /// A computer that rose by itself asks before it does anything.
    var asksFirst: Bool { if case .computer = kind { offered } else { false } }
}

extension AccountCard {
    /// Whether another phone of the account was there first, and can let this one in.
    var hasOlderPhone: Bool {
        devices.contains { !$0.computer && $0.signedIn && !$0.here && !$0.newer }
    }
}

extension AppModel {
    var signedIn: Bool { account.email != nil }

    /// The computers of the account that this phone doesn't have yet.
    var newComputers: [AccountDevice] { account.devices.filter { $0.computer && !$0.here } }

    /// A computer that took this phone off and is still on the account has one row: the account's,
    /// which can add it again.
    func tookThisPhoneOff(_ computer: String) -> Bool {
        machines.contains { $0.machine.id == computer && $0.gone }
    }
    var shownMachines: [MachineCard] {
        machines.filter { card in !(card.gone && newComputers.contains { $0.id == card.machine.id }) }
    }

    /// Whether another phone of the account was there first, and can let this one in.
    var hasOlderPhone: Bool { account.hasOlderPhone }

    /// A computer or a newer phone that joined rises by itself, once. What needs an answer comes first.
    func offerIfNew() {
        // A pairing that was still being checked turned out to have worked: nothing is left to offer.
        if let join, join.asksFirst, case .computer(let shown) = join.kind,
           account.devices.contains(where: { $0.id == shown.id && $0.here }) {
            self.join = nil
            return
        }
        guard join == nil, !accountShown, pairing == nil, newSession == nil, !askUp else { return }
        // Before anything else: nothing that came with it is used until this is answered.
        if account.letIn != nil {
            join = JoinRequest(kind: .letIn)
            return
        }
        // Found out while nobody was looking: it can't wait for somebody to open the account page.
        if account.warning != nil, !warned, openedAsk == nil {
            warned = true
            accountSheet = true
            return
        }
        // The offer of notifications comes first: that is how a new computer says it is there.
        guard !owesOffer, !typing, openedAsk == nil, !asksToShow.contains(where: { !hasCard($0) }) else { return }
        let new = account.devices.filter {
            !$0.here && ($0.computer || ($0.newer && $0.getsInto.isEmpty)) && !$0.heldBack
                && !declined.contains($0.id) && !offeredNow.contains($0.id)
                // Somebody took this phone off it: adding it again is for the person to start.
                && !tookThisPhoneOff($0.id)
        }
        // A phone that waits comes before a computer, which can wait.
        guard let device = new.first(where: { !$0.computer }) ?? new.first else { return }
        offeredNow.insert(device.id)
        join = JoinRequest(kind: device.computer ? .computer(device) : .phone(device), offered: true)
    }

    /// A tap on the notice of a new phone asks for its card again, if it was put away.
    func askAgain() {
        offeredNow.subtract(account.devices.filter { !$0.computer }.map(\.id))
    }

    /// What was put aside stays on the account page.
    func decline(_ device: String) {
        declined.insert(device)
        UserDefaults.standard.set(Array(declined), forKey: Self.declinedKey)
    }

    /// Its rows showed every computer that can be added, so none of these rises by itself any more.
    func accountClosed() {
        newComputers.map(\.id).filter { !declined.contains($0) }.forEach(decline)
        accountShown = false
    }

    static let declinedKey = "account.declined"
}
