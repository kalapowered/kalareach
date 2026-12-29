// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Notifications of asks that are over. The quiet push that takes one away can go missing, so what
// runs next takes it away.

import Foundation
@preconcurrency import UserNotifications

enum Delivered {
    /// Takes away a machine's notifications whose ask `isOver` says is over. What became of a button
    /// stays.
    static func remove(machine: String, where isOver: (_ ask: String, _ shown: UNNotification) -> Bool) async {
        await remove {
            let info = $0.request.content.userInfo
            guard info["outcome"] == nil, info["machine"] as? String == machine,
                  let ask = info["ask"] as? String
            else { return false }
            return isOver(ask, $0)
        }
    }

    static func remove(where isOver: (UNNotification) -> Bool) async {
        let center = UNUserNotificationCenter.current()
        let over = await center.deliveredNotifications().filter(isOver)
        guard !over.isEmpty else { return }
        center.removeDeliveredNotifications(withIdentifiers: over.map(\.request.identifier))
        // Removing takes a moment, and whatever runs this may be put to sleep when it returns.
        // Asking again waits.
        _ = await center.deliveredNotifications()
    }

    /// What a push says still waits on its machine.
    static func keep(_ open: OpenAsks, of machine: String) async {
        await remove(machine: machine) { ask, shown in
            let at = shown.request.content.userInfo["at"] as? NSNumber
            return !open.asks.contains(ask) && (at?.uint64Value ?? 0) < open.at
        }
    }
}
