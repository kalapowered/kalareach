// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The buttons a notification can have. Every answer but Deny needs Face ID or an unlocked phone,
// because it tells a program what to do.

import Foundation
@preconcurrency import UserNotifications

enum PushCategories {
    private static let permission = "permission"
    private static let paired = "paired"
    private static let needsYou = "needs-you"
    private static let questionPrefix = "question."
    /// For an ask whose words the notification cuts: the card draws all of it and adds what answers.
    static let cardPermission = "card.permission"
    static let cardQuestion = "card.question"
    /// A change inside the session's folder whose path and counts show: Allow from the start, and the
    /// card only shows its lines better.
    static let cardChange = "card.change"
    /// A question that shows whole: its answers from the start, and the card says what each means.
    static let cardChoices = "card.choices"

    static let allow = "allow"
    static let deny = "deny"
    static let remove = "remove"
    static let open = "open"
    static let reply = "reply"
    static let choicePrefix = "choice."

    /// How many buttons a question gets, the one for typing included. A question with more opens the app.
    private static let mostButtons = 5

    /// The category of the notification for a note, or nothing for one without buttons. The app acts on a
    /// button only if the notification has this one.
    static func identifier(for what: NoteWhat) -> String {
        switch what {
        case .permission: permission
        case .question(let ask, _, let choices, let free):
            (1...mostButtons).contains(choices.count + (free ? 1 : 0)) ? questionPrefix + ask : needsYou
        case .needsYou: needsYou
        case .paired: paired
        case .finished, .codeUsed, .removed, .over, .unknown: ""
        }
    }

    private static var allowAction: UNNotificationAction {
        UNNotificationAction(identifier: allow, title: "Allow", options: [.authenticationRequired])
    }

    private static var denyAction: UNNotificationAction {
        UNNotificationAction(identifier: deny, title: "Deny", options: [.destructive])
    }

    private static var openAction: UNNotificationAction {
        UNNotificationAction(identifier: open, title: "Open", options: [.foreground])
    }

    private static var fixed: [UNNotificationCategory] {
        [
            UNNotificationCategory(identifier: permission, actions: [allowAction, denyAction],
                                   intentIdentifiers: []),
            // Too much to answer from a notification: several questions, many choices, a dialog.
            UNNotificationCategory(identifier: needsYou, actions: [openAction], intentIdentifiers: []),
            // Removing needs the app's connections, which only an app in front has.
            UNNotificationCategory(identifier: paired, actions: [
                UNNotificationAction(identifier: remove, title: "Remove phone",
                                     options: [.authenticationRequired, .destructive, .foreground]),
            ], intentIdentifiers: []),
        ] + [cardPermission, cardQuestion, cardChange, cardChoices].map {
            UNNotificationCategory(identifier: $0, actions: start($0), intentIdentifiers: [])
        }
    }

    /// The buttons that a card opens with. Allow only for a change whose path and counts show without
    /// it: for anything else the card adds it once it has shown all of the words.
    static func start(_ category: String) -> [UNNotificationAction] {
        switch category {
        case cardChange: [allowAction, denyAction]
        case cardPermission: [denyAction, openAction]
        default: [openAction]
        }
    }

    /// The card's buttons once all of the ask has been on the screen.
    static func shown(_ whole: Whole) -> [UNNotificationAction] {
        guard !whole.question.isEmpty else {
            return (whole.allow ? [allowAction] : []) + [denyAction, openAction]
        }
        let answers = choiceActions(whole.choices.map(\.name), free: whole.free)
        return answers + (answers.count < mostButtons ? [openAction] : [])
    }

    /// The buttons of one question: its choices, and a field if something else can be typed.
    private static func question(_ identifier: String, choices: [String], free: Bool) -> UNNotificationCategory {
        UNNotificationCategory(identifier: identifier, actions: choiceActions(choices, free: free),
                               intentIdentifiers: [])
    }

    private static func choiceActions(_ choices: [String], free: Bool) -> [UNNotificationAction] {
        var actions: [UNNotificationAction] = choices.enumerated().map { index, name in
            UNNotificationAction(identifier: choicePrefix + String(index), title: name,
                                 options: [.authenticationRequired])
        }
        if free {
            actions.append(UNTextInputNotificationAction(
                identifier: reply, title: "Reply", options: [.authenticationRequired],
                textInputButtonTitle: "Send", textInputPlaceholder: "Your answer"))
        }
        return actions
    }

    /// Makes the buttons for a note known to the system, before its notification shows. Only the
    /// notification extension calls this: the set of categories is replaced as a whole, so it needs one
    /// writer.
    static func register(for what: NoteWhat) async {
        // Two pushes can arrive at once. One run at a time.
        let file = await lock()
        defer { if file >= 0 { close(file) } }
        let center = UNUserNotificationCenter.current()
        let shown = Set(await center.deliveredNotifications().map(\.request.content.categoryIdentifier))
        // A question of a few moments ago may not be on screen yet, so it is kept for a while.
        let now = Date().timeIntervalSince1970
        var recent = (UserDefaults.standard.dictionary(forKey: "questions") as? [String: Double] ?? [:])
            .filter { now - $0.value < 600 }
        var all = await center.notificationCategories().filter {
            $0.identifier.hasPrefix(questionPrefix) && (shown.contains($0.identifier) || recent[$0.identifier] != nil)
        }
        for category in fixed { all.insert(category) }
        if case .question(_, _, let choices, let free) = what, identifier(for: what).hasPrefix(questionPrefix) {
            let new = question(identifier(for: what), choices: choices.map(\.name), free: free)
            all = all.filter { $0.identifier != new.identifier }
            all.insert(new)
            recent[new.identifier] = now
        }
        UserDefaults.standard.set(recent, forKey: "questions")
        center.setNotificationCategories(all)
        // Reading them back waits until the system has the new set, before the lock goes.
        _ = await center.notificationCategories()
    }

    /// Locks a file until it is closed. It doesn't hold up a thread while it waits, and after two seconds
    /// it goes on anyway.
    private static func lock() async -> Int32 {
        let path = FileManager.default.temporaryDirectory.appendingPathComponent("categories.lock").path
        let file = Darwin.open(path, O_CREAT | O_RDWR, 0o600)
        var tries = 0
        while file >= 0, flock(file, LOCK_EX | LOCK_NB) != 0, tries < 200 {
            tries += 1
            try? await Task.sleep(for: .milliseconds(10))
        }
        return file
    }
}
