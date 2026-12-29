// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The name and the addresses that make a build KalaReach's own, as in `brand/src/lib.rs`.
// The mark, the icon and the wordmark font are beside this file. See `TRADEMARKS.md`.

import Foundation

enum Brand {
    static let name = "KalaReach"
    /// The wordmark is drawn in two colours, split here.
    static let wordStart = "Kala"
    static let wordEnd = "Reach"
    static let wordmarkFont = "KalaRegular"

    static let installUnix = "curl -fsSL https://reach.kala.to/install | sh"
    static let installUnixWget = "wget -qO- https://reach.kala.to/install | sh"
    static let installWindows = "irm https://reach.kala.to/install.ps1 | iex"
    static let pairScheme = "kalareach"

    static let site = URL(string: "https://reach.kala.to")!
    static let privacy = URL(string: "https://reach.kala.to/privacy")!
    static let support = URL(string: "https://reach.kala.to/support")!
    static let source = URL(string: "https://github.com/kalapowered/kalareach")!
}
