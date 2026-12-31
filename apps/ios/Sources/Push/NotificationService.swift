// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every push arrives sealed. This opens the seal and writes the real text and buttons. What can't be
// opened gets fixed words and no buttons, so that nobody can allow something that they cannot read.
// Only our server's plain notices have words of their own, and no buttons.

import UIKit
@preconcurrency import UserNotifications

final class NotificationService: UNNotificationServiceExtension, @unchecked Sendable {
    private let lock = NSLock()
    private var pending: ((UNNotificationContent) -> Void)?
    private var neutral: UNNotificationContent?

    override func didReceive(_ request: UNNotificationRequest,
                             withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void) {
        let plain = Self.unopened(request.content)
        lock.withLock { pending = contentHandler; neutral = plain }
        guard let sealed = request.content.userInfo["kr"] as? String,
              let opened = try? openNote(sealed: sealed, keep: KeychainStore())
        else {
            finish(plain)
            return
        }
        let content = Self.unopened(request.content)
        let note = opened.note
        content.title = note.title
        content.subtitle = note.folder
        content.body = note.body
        // What a turn asked at its end stands by itself, or the next word of the session covers it.
        content.threadIdentifier = note.asks ? "\(note.session)/asks" : note.session
        // The button reads the note again from the sealed text.
        content.userInfo["kr"] = sealed
        content.userInfo["mark"] = try? NoteChecks.mark(sealed, keep: KeychainStore())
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
        // A note is taken once, and only while it is new: whoever delivers pushes could send an old
        // one again. iOS shows something for every push, so an old one says nothing, quietly.
        let again = NoteChecks.again(sealed, in: "seen")
        let stale = NoteChecks.isOld(note)
        nonisolated(unsafe) let ready = content
        // Not `plain`: that one stays as it is for when the time runs out.
        nonisolated(unsafe) let quiet = Self.unopened(request.content)
        let identifier = request.identifier
        Task {
            // Apple hands a push over twice now and then. While the first one shows, it stays.
            var repeated = false
            if again, !stale { repeated = await Self.shows(sealed, as: identifier) }
            if stale || (again && !repeated) {
                quiet.interruptionLevel = .passive
                quiet.sound = nil
                finish(quiet)
                return
            }
            if repeated {
                ready.interruptionLevel = .passive
                ready.sound = nil
            }
            await Delivered.keep(note)
            let what = Self.buttons(for: note)
            var category = PushCategories.identifier(for: what)
            // Words that the notification cuts: the card shows them all and adds what answers.
            if let packed = note.whole, let whole = readWhole(packed: packed) {
                if !whole.question.isEmpty {
                    category = PushCategories.cardQuestion
                } else if case .permission = what {
                    category = PushCategories.cardChange
                } else {
                    category = PushCategories.cardPermission
                }
            } else if case .question(_, _, let choices, _) = what, choices.contains(where: { !$0.detail.isEmpty }) {
                // The question shows whole: the card adds what each choice means.
                category = PushCategories.cardChoices
            }
            if !category.isEmpty {
                await PushCategories.register(for: what)
                ready.categoryIdentifier = category
            }
            finish(ready)
        }
    }

    /// What the computer allows from here, unless this phone shows less of it than that takes:
    /// nobody allows or answers what is cut off. iOS shows only the start of the words, and larger
    /// text than usual, which the computer didn't count on, shows fewer still.
    private static func buttons(for note: Note) -> NoteWhat {
        // 17 points is the usual size of body text. About 200 letters show at any size near it, and
        // fewer by the square of how much larger the text is.
        let size = UIFont.preferredFont(forTextStyle: .body).pointSize
        // All of it has to show, or for a change that may be cut: its files and how much changes.
        let told = note.cutOk ? note.body.split(separator: "\n").prefix(3).joined(separator: "\n") : note.body
        // iOS shows 256, as UTF-16 counts them, also when the notification is held down.
        let cut = told.utf16.count > 256 || size > 17 && CGFloat(told.count) > 200 * 289 / (size * size)
        switch note.what {
        case .permission(let ask), .question(let ask, _, _, _):
            return cut ? .needsYou(ask: ask) : note.what
        default: return note.what
        }
    }

    private static func shows(_ sealed: String, as identifier: String) async -> Bool {
        await UNUserNotificationCenter.current().deliveredNotifications().contains {
            $0.request.identifier == identifier && $0.request.content.userInfo["kr"] as? String == sealed
        }
    }

    /// A notification with nothing of what came along with the push: no words, picture, group or
    /// place to go to. It is as urgent as the push said it was.
    private static func unopened(_ content: UNNotificationContent) -> UNMutableNotificationContent {
        let fixed = UNMutableNotificationContent()
        fixed.title = "KalaReach"
        fixed.body = "Open KalaReach to check your computers."
        fixed.sound = .default
        fixed.interruptionLevel = content.interruptionLevel
        return fixed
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
