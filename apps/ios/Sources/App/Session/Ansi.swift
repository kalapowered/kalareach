// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Terminal output as styled text: colours and weights are kept, every other control sequence is
// dropped, and a carriage return overwrites its line as it would on a screen.

import SwiftUI

enum Ansi {
    static func attributed(_ text: String) -> AttributedString {
        var out = AttributedString()
        var style = Style()
        walk(text) { run in
            var piece = AttributedString(run)
            style.apply(to: &piece)
            out += piece
        } sgr: { codes in
            style.read(codes)
        }
        return out
    }

    static func plain(_ text: String) -> String {
        var out = ""
        walk(text) { out += $0 } sgr: { _ in }
        return out
    }

    private static func walk(_ text: String, run: (String) -> Void, sgr: ([Int]) -> Void) {
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false)
        for (n, raw) in lines.enumerated() {
            var line = raw.unicodeScalars[...]
            if line.last == "\r" { line = line.dropLast() }
            // Only what was written after the last return is on the screen.
            if let back = line.lastIndex(of: "\r") { line = line[line.index(after: back)...] }
            var pending = String.UnicodeScalarView()
            var i = line.startIndex
            func flush() {
                if !pending.isEmpty { run(String(pending)) }
                pending = String.UnicodeScalarView()
            }
            while i < line.endIndex {
                let c = line[i]
                i = line.index(after: i)
                if c == "\u{1B}" {
                    flush()
                    escape(line, &i, sgr: sgr)
                } else if c == "\t" {
                    pending.append(contentsOf: "    ".unicodeScalars)
                } else if c.value >= 32, c != "\u{7F}" {
                    pending.append(c)
                }
            }
            flush()
            if n < lines.count - 1 { run("\n") }
        }
    }

    private static func escape(
        _ line: Substring.UnicodeScalarView, _ i: inout Substring.UnicodeScalarView.Index, sgr: ([Int]) -> Void
    ) {
        guard i < line.endIndex else { return }
        let kind = line[i]
        i = line.index(after: i)
        if kind == "[" {
            var parameters = ""
            while i < line.endIndex {
                let c = line[i]
                i = line.index(after: i)
                if c.value >= 0x40, c.value <= 0x7E {
                    if c == "m" {
                        sgr(parameters.split(separator: ";", omittingEmptySubsequences: false).map { Int($0) ?? 0 })
                    }
                    return
                }
                parameters.unicodeScalars.append(c)
            }
        } else if kind == "]" {
            // A title or a link: up to BEL or ESC \.
            while i < line.endIndex {
                let c = line[i]
                i = line.index(after: i)
                if c == "\u{07}" { return }
                if c == "\u{1B}" {
                    if i < line.endIndex { i = line.index(after: i) }
                    return
                }
            }
        } else if "()#%".unicodeScalars.contains(kind), i < line.endIndex {
            i = line.index(after: i)
        }
    }

    private struct Style {
        var fore: Color?
        var back: Color?
        var bold = false
        var dim = false
        var italic = false
        var underline = false
        var inverse = false

        mutating func read(_ codes: [Int]) {
            var i = 0
            while i < codes.count {
                let code = codes[i]
                switch code {
                case 0: self = Style()
                case 1: bold = true
                case 2: dim = true
                case 3: italic = true
                case 4: underline = true
                case 7: inverse = true
                case 22: (bold, dim) = (false, false)
                case 23: italic = false
                case 24: underline = false
                case 27: inverse = false
                case 30...37: fore = Ansi.colour(code - 30)
                case 39: fore = nil
                case 40...47: back = Ansi.colour(code - 40)
                case 49: back = nil
                case 90...97: fore = Ansi.colour(code - 90 + 8)
                case 100...107: back = Ansi.colour(code - 100 + 8)
                case 38, 48:
                    var colour: Color?
                    if i + 2 < codes.count, codes[i + 1] == 5 {
                        colour = Ansi.colour(codes[i + 2])
                        i += 2
                    } else if i + 4 < codes.count, codes[i + 1] == 2 {
                        colour = Color(
                            red: Double(codes[i + 2]) / 255, green: Double(codes[i + 3]) / 255,
                            blue: Double(codes[i + 4]) / 255)
                        i += 4
                    }
                    if code == 38 { fore = colour } else { back = colour }
                default: break
                }
                i += 1
            }
        }

        func apply(to piece: inout AttributedString) {
            var fore = fore
            var back = back
            if inverse { (fore, back) = (back ?? .ground, fore ?? .ink) }
            if dim { fore = (fore ?? .ink).opacity(0.65) }
            if let fore { piece.foregroundColor = fore }
            if let back { piece.backgroundColor = back }
            var intent = InlinePresentationIntent()
            if bold { intent.insert(.stronglyEmphasized) }
            if italic { intent.insert(.emphasized) }
            if !intent.isEmpty { piece.inlinePresentationIntent = intent }
            if underline { piece.underlineStyle = .single }
        }
    }

    /// The sixteen named colours, readable on paper and on black, then the 256-colour table.
    /// The sixteen colours, light and dark: the same on every phone, and each readable on the ground.
    static let named: [(light: UInt32, dark: UInt32)] = [
        (0x071217, 0x8FA2A8), (0xB03A2E, 0xF59186), (0x2C6E4F, 0x80CBA4), (0x875300, 0xE6C36A),
        (0x2457A6, 0x8AB4F8), (0x7B3F92, 0xD7A6E8), (0x1D6B73, 0x7FD0D6), (0x626874, 0xEDEFEC),
        (0x48515C, 0xA3B3B8), (0xC4473A, 0xFFB0A6), (0x3A7F5E, 0xA6E3C1), (0x9A6200, 0xF5D98B),
        (0x3A6BBA, 0xADC8FA), (0x8E52A6, 0xE6C2F2), (0x2A7D86, 0xA8E4E8), (0x071217, 0xFFFFFF),
    ]

    static func colour(_ n: Int) -> Color {
        if n >= 0, n < 16 {
            let (light, dark) = named[n]
            return Color(uiColor: UIColor { traits in
                let hex = traits.userInterfaceStyle == .dark ? dark : light
                return UIColor(
                    red: CGFloat((hex >> 16) & 0xFF) / 255, green: CGFloat((hex >> 8) & 0xFF) / 255,
                    blue: CGFloat(hex & 0xFF) / 255, alpha: 1)
            })
        }
        if n >= 232, n < 256 {
            return Color(white: Double(8 + (n - 232) * 10) / 255)
        }
        if n >= 16, n < 232 {
            let v = n - 16
            let level = { (i: Int) in i == 0 ? 0.0 : Double(55 + i * 40) / 255 }
            return Color(red: level(v / 36), green: level(v / 6 % 6), blue: level(v % 6))
        }
        return .ink
    }
}
