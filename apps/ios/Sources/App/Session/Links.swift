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

    /// The file of the computer that a link in a reply names, without the line it points at: a whole
    /// path, one from the session's folder, or "file://". Nil for any other address.
    func computerFile(in folder: String) -> String? {
        var link = absoluteString
        if link.lowercased().hasPrefix("file://") {
            link = String(link.dropFirst(7))
            if link.lowercased().hasPrefix("localhost/") { link = String(link.dropFirst(9)) }
            // "file:///C:/notes.txt" names a file on Windows.
            if link.firstMatch(of: /^\/[A-Za-z]:/) != nil { link = String(link.dropFirst()) }
        } else if let scheme = link.firstMatch(of: /^([A-Za-z][A-Za-z0-9+.\-]+):/) {
            // "app.py:12" reads as a scheme too, but is a name with a line number.
            guard link.firstMatch(of: /^[^\/:]+:[0-9]+(:[0-9]+)?$/) != nil,
                  !["tel", "sms", "fax", "facetime", "geo"].contains(scheme.1.lowercased())
            else { return nil }
        }
        link.replace(/(#L[0-9]+(C[0-9]+)?(-L?[0-9]+(C[0-9]+)?)?|(:[0-9]+){1,2})$/, with: "")
        // Nor is a heading or a query part of the name: "README.md#usage", "a.md?plain=1".
        link.replace(/[#?][^\/\\.#?]*$/, with: "")
        var path = link.removingPercentEncoding ?? link
        // "#a-heading" points into the reply itself.
        guard !path.isEmpty, !path.hasPrefix("#") else { return nil }
        if path.hasPrefix("/") || path.hasPrefix("~/") || path.hasPrefix("\\")
            || path.firstMatch(of: /^[A-Za-z]:[\/\\]/) != nil
        {
            return path
        }
        if path.hasPrefix("./") { path = String(path.dropFirst(2)) }
        return folder + (folder.contains("\\") && !folder.contains("/") ? "\\" : "/") + path
    }
}

/// Names a reply's files by their whole path, from the folder the reply was written in: the session
/// may have moved to another since.
private struct LinksStart: ViewModifier {
    let folder: String?
    @Environment(\.openURL) private var open

    func body(content: Content) -> some View {
        content.environment(\.openURL, OpenURLAction { url in
            open(whole(url) ?? url)
            return .handled
        })
    }

    private func whole(_ url: URL) -> URL? {
        guard let folder, folder.hasPrefix("/") || folder.firstMatch(of: /^[A-Za-z]:/) != nil,
              !url.opensOutside, let path = url.computerFile(in: folder), path.hasPrefix(folder),
              let escaped = path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed)
        else { return nil }
        return URL(string: (path.hasPrefix("/") ? "file://" : "file:///") + escaped)
    }
}

extension View {
    /// The files that a reply's links name are read from this folder, where the reply gives one.
    func linksStart(in folder: String?) -> some View { modifier(LinksStart(folder: folder)) }

    /// An address tapped inside opens in the browser, or here where it means the computer itself.
    /// `other` says what becomes of an address that doesn't mean the computer.
    func opensLinks(
        of machine: String, web: Binding<WebTarget?>,
        other: @escaping (URL) -> OpenURLAction.Result = { $0.opensOutside ? .systemAction : .discarded }
    ) -> some View {
        environment(\.openURL, OpenURLAction { url in
            if let port = url.computerPort {
                web.wrappedValue = WebTarget(port: port, address: url.absoluteString)
                return .handled
            }
            return other(url)
        })
        .fullScreenCover(item: web) { WebAppView(machine: machine, port: $0.port, address: $0.address) }
        .holdsBackSheet(web.wrappedValue != nil) { web.wrappedValue = nil }
    }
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

    /// The web addresses of a screen row by row: where each is, counted in characters of that row, and
    /// what it opens. A row whose line goes on is read with the next ones, so that an address opens whole.
    static func addresses(inRows rows: [String], wraps: Set<Int>) -> [[(range: Range<Int>, url: URL)]] {
        var found = [[(range: Range<Int>, url: URL)]](repeating: [], count: rows.count)
        var first = 0
        while first < rows.count {
            var last = first
            while wraps.contains(last), last + 1 < rows.count { last += 1 }
            let line = rows[first...last].joined()
            for (range, url) in addresses(in: line) {
                let from = line.distance(from: line.startIndex, to: range.lowerBound)
                let to = from + line.distance(from: range.lowerBound, to: range.upperBound)
                var start = 0
                for row in first...last {
                    let end = start + rows[row].count
                    if from < end, to > start { found[row].append((max(from - start, 0)..<(min(to, end) - start), url)) }
                    start = end
                }
            }
            first = last + 1
        }
        return found
    }

    /// Those addresses in a screen's words, tappable and underlined.
    static func linked(_ text: AttributedString) -> AttributedString {
        var text = text
        let plain = String(text.characters)
        for (range, url) in addresses(in: plain) {
            let start = text.characters.index(
                text.startIndex, offsetBy: plain.distance(from: plain.startIndex, to: range.lowerBound))
            let end = text.characters.index(start, offsetBy: plain.distance(from: range.lowerBound, to: range.upperBound))
            text[start..<end].link = url
            text[start..<end].underlineStyle = .single
        }
        return text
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
