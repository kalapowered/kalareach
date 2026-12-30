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
    /// and what was tapped or written just before the phone was locked still arrives: both are done
    /// before the connections close. What doesn't arrive is said in a notification.
    static func leave(model: AppModel) {
        let core = model.core
        let answers = model.deliveries.filter { $0.value.failed == nil }.map(\.key)
        let said = core.unconfirmed().filter { $0.failed == nil }.map(\.id)
        let busy = { @MainActor in
            Registration.shared.busy || core.pushBusy() || PushHooks.answering > 0
                || answers.contains { model.deliveries[$0].map { $0.failed == nil } ?? false }
                || core.unconfirmed().contains { said.contains($0.id) && $0.failed == nil }
        }
        guard busy() else { return core.active(active: false) }
        // Unless the app is back in front meanwhile.
        let close = { @MainActor in
            guard UIApplication.shared.applicationState == .background else { return }
            tell(model, answers: answers, said: said)
            core.active(active: false)
        }
        let more = BackgroundTime("leave", expired: close)
        // Longer than the twenty seconds after which the core gives up on an answer, so that this is
        // seen, and within the half a minute that the system gives.
        let until = ContinuousClock.now + .seconds(25)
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

    /// Ends the name of each notification about a message.
    nonisolated private static let unsent = "/unsent"

    /// The app is in front, where it says itself what became of each message.
    static func opened() async {
        await Delivered.remove { $0.request.identifier.hasSuffix(unsent) }
    }

    /// Says what of the things on their way when the app was left didn't get there, or isn't known to.
    private static func tell(_ model: AppModel, answers: [String], said: [String]) {
        let center = UNUserNotificationCenter.current()
        for id in answers {
            // What arrived is not in the list any more.
            guard let delivery = model.deliveries.removeValue(forKey: id) else { continue }
            let open = delivery.ask
            center.add(PushHooks.outcome(
                delivery.failed ?? "It may not have arrived. Open the app to check.",
                id: open.id + "/outcome", title: "\(open.ask.appName) on \(open.machine.name)",
                thread: open.ask.session,
                about: ["machine": open.machine.id, "session": open.ask.session, "ask": open.ask.id],
                failed: true))
        }
        // That a message still waits is said once. That it failed is news each time.
        for message in model.core.unconfirmed()
        where said.contains(message.id) && (message.failed != nil || !model.told.contains(message.id)) {
            model.told.insert(message.id)
            let card = model.card(message.machine)
            let session = card?.sessions.first { $0.id == message.session }
            let words = message.failed?.text ?? (message.sent
                ? "Your message may not have arrived. Open the app to check."
                : "Your message hasn't been sent yet. Open the app to send it.")
            center.add(PushHooks.outcome(
                words, id: message.id + unsent,
                title: [session?.displayName, card?.machine.name].compactMap { $0 }.joined(separator: " on "),
                thread: message.session, about: ["machine": message.machine, "session": message.session],
                failed: true))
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
