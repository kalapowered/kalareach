// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Notifications of asks that are over. The quiet push that takes one away can go missing, so what
// runs next takes it away.

import Foundation
@preconcurrency import UserNotifications

enum Delivered {
    /// Takes away a machine's notifications whose ask `isOver` says is over. What became of a button
    /// stays.
    static func remove(
        machine: String, where isOver: @Sendable (_ ask: String, _ shown: UNNotification) -> Bool
    ) async {
        await remove {
            let info = $0.request.content.userInfo
            guard info["outcome"] == nil, info["machine"] as? String == machine,
                  let ask = info["ask"] as? String
            else { return false }
            return isOver(ask, $0)
        }
    }

    static func remove(where isOver: @Sendable (UNNotification) -> Bool) async {
        let center = UNUserNotificationCenter.current()
        let over = await center.deliveredNotifications().filter(isOver)
        guard !over.isEmpty else { return }
        center.removeDeliveredNotifications(withIdentifiers: over.map(\.request.identifier))
        // Removing takes a moment, and whatever runs this may be put to sleep when it returns.
        // Asking again waits.
        _ = await center.deliveredNotifications()
    }

    /// A push says what still waits on its machine: what was asked before it and isn't listed goes.
    static func keep(_ note: Note) async {
        guard let open = note.open else { return }
        await remove(machine: note.machine) { ask, shown in
            // One that doesn't say when it was asked may be newer than this word: it stays.
            guard let at = shown.request.content.userInfo["at"] as? NSNumber else { return false }
            return !open.contains(ask) && at.uint64Value < note.sent
        }
    }
}
