// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What lets the person find their place in a conversation again: when its rows began, and what was
// its newest row when they last looked at its end.

import Foundation

/// The end of a conversation as the person last saw it.
struct Stopped: Codable, Equatable {
    /// The newest row, and when it or the one before it began, by the computer's clock.
    var place: UInt64
    var began: UInt64
    /// When it was seen, by this phone's clock.
    var seen: Date

    /// This row came after it. What they said themselves is no news, and what a program reads back from an old
    /// record comes last but is older. A minute more or less, because a record and a program don't take the time
    /// of a row at the same moment.
    func misses(_ item: Item, began: UInt64?) -> Bool {
        guard !item.isSaid, item.place > place, let began else { return false }
        return began + 60_000 >= self.began
    }
}

/// The line above the first row that is new to the person.
struct NewSince: Equatable {
    var place: UInt64
    var seen: Date
    var from: Stopped
    /// The person has been there since they came back.
    var found = false
}

extension Item {
    /// When it began, where that is known: a run has the time of its last change, which is its end.
    var began: UInt64? {
        guard at > 0 else { return nil }
        guard case .ran(_, _, let state, _, _, _, let took, _, _, _) = what else { return at }
        if let took { return at - min(took, at) }
        return state == .stopped ? nil : at
    }

    /// Its time is that of its last change: a list of steps is written again, a question answered.
    var mayHaveChanged: Bool {
        switch what {
        case .said, .wrote, .thought, .note: false
        case .ran(_, _, _, _, _, _, let took, _, _, _): took == nil
        default: true
        }
    }

    /// The person said it, here or at the computer.
    var isSaid: Bool { if case .said = what { true } else { false } }

    /// More of this text is coming.
    var isWriting: Bool { if case .wrote(_, let writing) = what { writing } else { false } }

    /// It has its place: it neither waits its turn nor is held back.
    var stands: Bool {
        if case .said(_, _, let queued, let held) = what { !queued && !held } else { true }
    }
}

extension UInt64 {
    /// Rows of the same ten minutes of the clock stand under one time. In Nepal they begin five minutes apart
    /// from everybody else's.
    func tenMinutes(_ zone: Int) -> Int { (Int(self / 1000) + zone) / 600 }
}
