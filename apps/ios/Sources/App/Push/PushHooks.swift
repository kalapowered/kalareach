// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where notifications meet the app: the phone's push token, and the buttons on a notification.

import Foundation
import UserNotifications

@MainActor
enum PushHooks {
    /// The system gave this phone a push token. The core registers it and gives every machine its
    /// own pass to push to it.
    static func registered(token: Data, core: any CoreProtocol) {
        let hex = token.map { String(format: "%02x", $0) }.joined()
        let sandbox = Bundle.main.object(forInfoDictionaryKey: "KRPushEnvironment") as? String == "development"
        let topic = Bundle.main.bundleIdentifier ?? ""
        Task { try? await core.setPushToken(token: .apns(token: hex, sandbox: sandbox, topic: topic)) }
    }

    /// A button of a notification, pressed while the app was away.
    nonisolated static func handle(_ response: UNNotificationResponse) async {}
}
