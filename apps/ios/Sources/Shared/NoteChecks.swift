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

    /// What the extension leaves on a notification that it wrote, so that the app knows it at a
    /// button. The words can't say that: iOS keeps only the start of long ones, and a push that
    /// passes the extension by can put others there. Only this phone can make the mark, because its
    /// key stays in the keychain.
    static func mark(_ sealed: String, keep: KeychainStore) throws -> String {
        let code = HMAC<SHA256>.authenticationCode(for: Data(sealed.utf8), using: try markKey(keep))
        return Data(code).base64EncodedString()
    }

    private static func markKey(_ keep: KeychainStore) throws -> SymmetricKey {
        let name = "notification-mark"
        if let kept = try keep.load(name: name) { return SymmetricKey(data: kept) }
        _ = keep.add(name: name, value: SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) })
        // Two pushes can be at work at once: what counts is the key that got in.
        guard let kept = try keep.load(name: name) else { throw Unreadable.Locked }
        return SymmetricKey(data: kept)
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
