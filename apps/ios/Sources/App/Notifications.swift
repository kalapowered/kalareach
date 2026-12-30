// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Asking for notifications, once, with a reason, and seeing that this phone gets registered for them.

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
        if allowed { register() }
    }

    /// A new token can come at any start, and the person may have turned notifications off in iOS
    /// Settings since.
    static func refresh(core: any CoreProtocol) async {
        switch await status() {
        case .authorized, .provisional, .ephemeral: register()
        case .denied:
            Registration.shared.ended(nil)
            try? await core.setPushToken(token: nil)
        default: break
        }
    }

    private static func register() {
        Registration.shared.asked()
        UIApplication.shared.registerForRemoteNotifications()
    }

    /// The app is going away. Somebody who closes it right after pairing still gets notifications,
    /// and an answer tapped just before the phone was locked still arrives: both are done before the
    /// connections close.
    static func leave(model: AppModel) {
        let core = model.core
        let busy = { @MainActor in
            Registration.shared.busy || core.pushBusy() || PushHooks.answering > 0
                || model.answering.values.contains { $0.state == .sending }
        }
        guard busy() else { return core.active(active: false) }
        // Unless the app is back in front meanwhile.
        let close = { @MainActor in
            if UIApplication.shared.applicationState == .background { core.active(active: false) }
        }
        let more = BackgroundTime("register", expired: close)
        // The system gives about half a minute.
        let until = ContinuousClock.now + .seconds(20)
        Task {
            while ContinuousClock.now < until, UIApplication.shared.applicationState == .background, busy() {
                try? await Task.sleep(for: .milliseconds(200))
            }
            close()
            // The machines are told goodbye first, which takes a moment.
            try? await Task.sleep(for: .milliseconds(600))
            more.end()
        }
    }
}

/// A little more time from the system for something that has to finish after the app is left.
@MainActor
final class BackgroundTime {
    private var id = UIBackgroundTaskIdentifier.invalid

    /// `expired` runs when the system takes the time back, before the app is stopped.
    init(_ name: String, expired: @escaping @MainActor () -> Void) {
        id = UIApplication.shared.beginBackgroundTask(withName: name) { [weak self] in
            expired()
            self?.end()
        }
    }

    func end() {
        guard id != .invalid else { return }
        UIApplication.shared.endBackgroundTask(id)
        id = .invalid
    }
}

/// How registering this phone for notifications went, for Settings.
@MainActor @Observable
final class Registration {
    static let shared = Registration()

    /// Why this phone isn't registered, in words for the person, or nothing.
    private(set) var failure: String?
    /// Apple has been asked for this phone's token, or what it gave is being registered.
    private(set) var busy = false

    func asked() { busy = true }

    func ended(_ failure: String?) {
        busy = false
        self.failure = failure
    }
}
