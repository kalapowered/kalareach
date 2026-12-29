// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every push arrives sealed. This opens the seal and writes the real text and buttons. What can't be
// opened gets fixed words and no buttons: whoever delivers a push puts no words on the screen, and
// nobody can allow something that they cannot read.

import CryptoKit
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
        content.body = note.body
        content.threadIdentifier = note.session
        // The button reads the note again from the sealed text.
        content.userInfo["kr"] = sealed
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
        let again = Self.seenBefore(sealed)
        let stale = Self.isOld(note)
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
            let category = PushCategories.identifier(for: what)
            if !category.isEmpty {
                await PushCategories.register(for: what)
                ready.categoryIdentifier = category
            }
            finish(ready)
        }
    }

    /// What the computer allows from here, unless text on this phone is larger than usual: the
    /// computer counted what usual text shows, and there is no Allow for what is cut off.
    private static func buttons(for note: Note) -> NoteWhat {
        // 17 points is the usual size of body text. About 200 letters show at any size near it, and
        // fewer by the square of how much larger the text is.
        let size = UIFont.preferredFont(forTextStyle: .body).pointSize
        // All of it has to show, or for a change that may be cut: its files and how much changes.
        let told = note.cutOk ? note.body.split(separator: "\n").prefix(3).joined() : note.body
        if case .permission(let ask) = note.what, size > 17, CGFloat(told.count) > 200 * 289 / (size * size) {
            return .needsYou(ask: ask)
        }
        return note.what
    }

    /// Older than Apple keeps it for a phone that is off (a day, a week for one about pairing), with a
    /// day for clocks that differ.
    private static func isOld(_ note: Note) -> Bool {
        let days: Double = switch note.what {
        case .paired, .codeUsed: 8
        default: 2
        }
        // A `kr` that doesn't say when it sent keeps trying for a month after it was asked.
        let (from, most) = note.sent > 0 ? (note.sent, days) : (note.at, 31)
        return Date().timeIntervalSince1970 - Double(from) / 1000 > most * 24 * 60 * 60
    }

    /// Two pushes can be at work at once.
    private static let seen = NSLock()

    /// Whether these bytes came before, and keeps that they did. `kr` seals every send anew.
    private static func seenBefore(_ sealed: String) -> Bool {
        // The sealed bytes, not the text: space around it changes nothing for the seal.
        let bytes = Data(base64Encoded: sealed, options: .ignoreUnknownCharacters) ?? Data(sealed.utf8)
        let key = SHA256.hash(data: bytes).prefix(16).map { String(format: "%02x", $0) }.joined()
        seen.lock()
        defer { seen.unlock() }
        let now = Date().timeIntervalSince1970
        var kept = UserDefaults.standard.dictionary(forKey: "seen") as? [String: Double] ?? [:]
        let before = kept[key] != nil
        // Anything older is turned away by its age.
        kept = kept.filter { now - $0.value < 32 * 24 * 60 * 60 }
        kept[key] = now
        UserDefaults.standard.set(kept, forKey: "seen")
        return before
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
        fixed.body = "Something on one of your machines needs you."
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
