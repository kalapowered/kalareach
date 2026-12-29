// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every push arrives sealed, with a neutral text in the clear. This opens the seal and writes the real
// text and buttons. What can't be opened keeps the neutral text and gets no buttons, so nobody can
// allow something that they cannot read.

@preconcurrency import UserNotifications

final class NotificationService: UNNotificationServiceExtension, @unchecked Sendable {
    private let lock = NSLock()
    private var pending: ((UNNotificationContent) -> Void)?
    private var neutral: UNNotificationContent?

    override func didReceive(_ request: UNNotificationRequest,
                             withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void) {
        let plain = Self.bare(request.content)
        lock.withLock { pending = contentHandler; neutral = plain }
        guard let sealed = request.content.userInfo["kr"] as? String,
              let opened = try? openNote(sealed: sealed, keep: KeychainStore())
        else {
            finish(plain)
            return
        }
        let content = Self.bare(request.content)
        let note = opened.note
        content.title = note.title
        content.body = note.body
        content.threadIdentifier = note.session
        content.userInfo["machine"] = note.machine
        content.userInfo["session"] = note.session
        content.userInfo["at"] = NSNumber(value: note.at)
        switch note.what {
        case .permission(let ask), .question(let ask, _, _, _), .needsYou(let ask):
            content.userInfo["ask"] = ask
        case .finished:
            // Nothing waits for the person, so it doesn't break a Focus.
            content.interruptionLevel = .active
        default:
            break
        }
        // A note that turns up again long after its time gets no buttons.
        let age = Date().timeIntervalSince1970 - Double(note.at) / 1000
        nonisolated(unsafe) let ready = content
        Task {
            if let open = note.open { await Delivered.keep(open, of: note.machine) }
            let category = PushCategories.identifier(for: note.what)
            if !category.isEmpty, age < 7 * 24 * 60 * 60 {
                await PushCategories.register(for: note.what)
                ready.categoryIdentifier = category
            }
            finish(ready)
        }
    }

    /// The push as it came, without anything that whoever delivered it could add around our words.
    private static func bare(_ content: UNNotificationContent) -> UNMutableNotificationContent {
        let copy = content.mutableCopy() as! UNMutableNotificationContent
        copy.subtitle = ""
        copy.categoryIdentifier = ""
        return copy
    }

    override func serviceExtensionTimeWillExpire() {
        if let neutral = lock.withLock({ neutral }) { finish(neutral) }
    }

    private func finish(_ content: UNNotificationContent) {
        let handler = lock.withLock { () -> ((UNNotificationContent) -> Void)? in
            defer { pending = nil }
            return pending
        }
        handler?(content)
    }
}
