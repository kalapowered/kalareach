// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Asking for notifications, once, with a reason.

import UIKit
import UserNotifications

@MainActor
enum Notifications {
    static func status() async -> UNAuthorizationStatus {
        await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
    }

    static func ask() async {
        let allowed = (try? await UNUserNotificationCenter.current()
            .requestAuthorization(options: [.alert, .sound, .badge])) ?? false
        if allowed { UIApplication.shared.registerForRemoteNotifications() }
    }

    /// A new token can come at any start, and the person may have turned notifications off in iOS
    /// Settings since.
    static func refresh(core: any CoreProtocol) async {
        switch await status() {
        case .authorized, .provisional, .ephemeral: UIApplication.shared.registerForRemoteNotifications()
        case .denied: try? await core.setPushToken(token: nil)
        default: break
        }
    }
}
