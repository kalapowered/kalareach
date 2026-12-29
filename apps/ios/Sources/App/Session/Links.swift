// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where a tapped address goes. One that means the computer itself opens here, through the computer:
// the phone's browser can't reach it.

import SwiftUI

extension URL {
    /// The port of an address that means the computer itself.
    var computerPort: UInt16? {
        guard scheme == "http" || scheme == "https",
              ["localhost", "127.0.0.1", "0.0.0.0", "::1", "::"].contains(host()?.lowercased() ?? "")
        else { return nil }
        return UInt16(exactly: port ?? (scheme == "https" ? 443 : 80))
    }

    /// Web pages and mail open outside the app. Nothing else does: the text may be the agent's.
    var opensOutside: Bool { ["http", "https", "mailto"].contains(scheme?.lowercased() ?? "") }
}

enum Links {
    /// An address of the computer as programs print it, with or without "http://".
    private nonisolated(unsafe) static let local =
        /(?:https?:\/\/)?(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]):[0-9]{2,5}(?:[\/?#][^\s"'`<>()\[\]]*)?/

    /// A web address written out, or one of the computer without the "http://".
    private nonisolated(unsafe) static let written =
        /https?:\/\/[^\s"'`<>]+|(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]):[0-9]{2,5}(?:[\/?#][^\s"'`<>]*)?/

    /// The web addresses in a line of plain text, where each is and what it opens.
    static func addresses(in line: String) -> [(range: Range<String.Index>, url: URL)] {
        line.matches(of: written).compactMap { match in
            var address = match.output
            if !address.hasPrefix("http") {
                let before = line[..<match.range.lowerBound].last
                if let before, before.isLetter || before.isNumber || "-.@/:".contains(before) { return nil }
            }
            // A full stop or a bracket that only follows it in the sentence isn't part of it.
            while let last = address.last,
                  ".,;:!?]}*_".contains(last)
                      || last == ")" && address.filter({ $0 == ")" }).count > address.filter({ $0 == "(" }).count
            {
                address.removeLast()
            }
            let scheme = address.hasPrefix("http") ? "" : "http://"
            guard let url = URL(string: scheme + address) else { return nil }
            return (match.range.lowerBound..<address.endIndex, url)
        }
    }

    /// Makes those addresses in agent text tappable, also in code within a line. Code blocks stay as
    /// they are.
    static func link(_ text: inout AttributedString) {
        for run in text.runs where run.link == nil {
            let block = run.presentationIntent?.components.contains { if case .codeBlock = $0.kind { true } else { false } }
            if block == true { continue }
            let piece = String(text[run.range].characters)
            for match in piece.matches(of: local) {
                let before = piece[..<match.range.lowerBound].last
                if let before, before.isLetter || before.isNumber || "-.@/".contains(before) { continue }
                var address = String(match.output)
                while let last = address.last, ".,;:!?".contains(last) { address.removeLast() }
                let scheme = address.hasPrefix("http") ? "" : "http://"
                guard let url = URL(string: scheme + address) else { continue }
                let start = text.characters.index(
                    run.range.lowerBound, offsetBy: piece.distance(from: piece.startIndex, to: match.range.lowerBound))
                let end = text.characters.index(start, offsetBy: address.count)
                text[start..<end].link = url
            }
        }
    }
}

/// A page of the computer to show.
struct WebTarget: Identifiable {
    let port: UInt16
    let address: String
    var id: String { address }
}
