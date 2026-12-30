// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where the person was and what they were writing, for when the system ends the app behind their
// back. Written as the app leaves the front, into the core's folder, which no backup holds, and thrown
// away once it is in front again: what is sent from then on is never brought back by an older copy.
// Messages on their way are the core's to keep.

import Foundation

struct Kept: Codable {
    var path: [Route] = []
    /// The session on top of the path showed its Terminal.
    var terminal = false
    var tab: HomeTab = .machines
    /// The account page was up as a sheet, from the first screen.
    var account = false
    /// The pairing screen was up. What was typed of the code is not kept: it is a key to the computer.
    var pairing = false
    var messages: [SessionRef: Message] = [:]
    /// By the ask's `mark`.
    var answers: [String: AnswerDraft] = [:]

    struct Message: Codable {
        var text: String
        var begunOver: UInt64?
        var begunFor: String?
        /// What stood for each file that was in the bar. The files didn't go, and aren't kept.
        var files: [String]
    }

    /// Not in Caches: the system empties that when space runs short, which is also when it ends apps.
    private static let file = URL.applicationSupportDirectory.appending(path: "core/kept.json")

    static func read() -> Kept {
        (try? JSONDecoder().decode(Kept.self, from: Data(contentsOf: file))) ?? Kept()
    }

    /// Not at the read: the system also starts the app where nobody sees it, and may end it again.
    static func discard() { try? FileManager.default.removeItem(at: file) }

    func write() {
        guard let data = try? JSONEncoder().encode(self) else { return }
        // The core makes its folder. The stand-in makes none.
        try? FileManager.default.createDirectory(
            at: Kept.file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: Kept.file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }
}
