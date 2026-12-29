// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What both the extension and the app ask of a note before they act on it: whoever delivers pushes
// could send an old one again, past the extension too.

import CryptoKit
import Foundation

enum NoteChecks {
    /// Older than Apple keeps it for a phone that is off (a day, a week for one about pairing), with a
    /// day for clocks that differ.
    static func isOld(_ note: Note) -> Bool {
        let days: Double = switch note.what {
        case .paired, .codeUsed, .removed: 8
        default: 2
        }
        // A `kr` that doesn't say when it sent keeps trying for a month after it was asked.
        let (from, most) = note.sent > 0 ? (note.sent, days) : (note.at, 31)
        return Date().timeIntervalSince1970 - Double(from) / 1000 > most * 24 * 60 * 60
    }

    /// Two pushes can be at work at once.
    private static let lock = NSLock()

    /// Whether these bytes came before to this list, and keeps that they did. `kr` seals every send
    /// anew.
    static func again(_ sealed: String, in list: String) -> Bool {
        // The sealed bytes, not the text: space around it changes nothing for the seal.
        let bytes = Data(base64Encoded: sealed, options: .ignoreUnknownCharacters) ?? Data(sealed.utf8)
        let key = SHA256.hash(data: bytes).prefix(16).map { String(format: "%02x", $0) }.joined()
        lock.lock()
        defer { lock.unlock() }
        let now = Date().timeIntervalSince1970
        var kept = UserDefaults.standard.dictionary(forKey: list) as? [String: Double] ?? [:]
        let before = kept[key] != nil
        // Anything older is turned away by its age.
        kept = kept.filter { now - $0.value < 32 * 24 * 60 * 60 }
        kept[key] = now
        UserDefaults.standard.set(kept, forKey: list)
        return before
    }
}
