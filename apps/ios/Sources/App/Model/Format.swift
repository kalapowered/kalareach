// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The words the app says about times, folders, sizes and states.

import Foundation

extension Session: Identifiable {}
extension Ask: Identifiable {}
extension Item: Identifiable {}
extension Sending: Identifiable {}
extension Phone: Identifiable {}
extension InstalledApp: Identifiable {}
extension Machine: Identifiable {}
extension PaletteCommand: Identifiable {}
extension PickChoice: Identifiable {}
extension Choice: Identifiable {}
extension Question: Identifiable {}
extension MachineCard: Identifiable { public var id: String { machine.id } }

extension UInt64 {
    /// Milliseconds since 1970 as a date.
    var date: Date { Date(timeIntervalSince1970: Double(self) / 1000) }
}

extension Date {
    var millis: UInt64 { UInt64(max(0, timeIntervalSince1970 * 1000)) }
}

enum Words {
    /// "Wants to run a command": what an agent asks to do, said as its asking and not as an order.
    /// One that is a question already stays as it is.
    static func wants(_ title: String, _ lead: String) -> String {
        guard !title.hasSuffix("?"), let first = title.first else { return title }
        return "\(lead) \(first.lowercased())\(title.dropFirst())"
    }

    /// A command inside a sentence, such as "kr pair". It stays on one line: broken in two, its first
    /// word reads as part of the sentence.
    static func typed(_ command: String) -> String {
        command.replacing(" ", with: "\u{A0}").replacing("-", with: "\u{2011}")
    }

    /// "40 s", "12 min", "3 h", "2 days". A number and its unit stay on one line.
    static func span(_ seconds: TimeInterval) -> String {
        let s = Int(max(0, seconds))
        if s < 60 { return "\(max(1, s))\u{A0}s" }
        if s < 3600 { return "\(s / 60)\u{A0}min" }
        if s < 86_400 { return "\(s / 3600)\u{A0}h" }
        let days = s / 86_400
        return days == 1 ? "1 day" : "\(days) days"
    }

    /// "just now", "5 min ago", "2 hours ago".
    static func ago(_ millis: UInt64, now: Date = .now) -> String {
        let s = Int(max(0, now.timeIntervalSince(millis.date)))
        if s < 60 { return "just now" }
        if s < 3600 { return "\(s / 60) min ago" }
        if s < 86_400 { return s / 3600 == 1 ? "1 hour ago" : "\(s / 3600) hours ago" }
        return s / 86_400 == 1 ? "yesterday" : "\(s / 86_400) days ago"
    }

    static func clock(_ millis: UInt64) -> String {
        millis.date.formatted(date: .omitted, time: .shortened)
    }

    /// "08:13", "Yesterday 23:50", "28 Dec, 23:50". `inside` a sentence yesterday is a small word.
    static func moment(_ date: Date, today: Date, inside: Bool = false) -> String {
        let time = date.formatted(date: .omitted, time: .shortened)
        let calendar = Calendar.current
        let day = calendar.startOfDay(for: date)
        if day == calendar.startOfDay(for: today) { return time }
        if calendar.date(byAdding: .day, value: 1, to: day) == calendar.startOfDay(for: today) {
            return "\(inside ? "yesterday" : "Yesterday") \(time)"
        }
        let style = Date.FormatStyle.dateTime.day().month(.abbreviated)
        let year = calendar.isDate(date, equalTo: today, toGranularity: .year)
        return "\(date.formatted(year ? style : style.year())), \(time)"
    }

    /// "0.1 s", "12 s", "4 min".
    static func took(_ millis: UInt64) -> String {
        if millis < 10_000 { return String(format: "%.1f\u{A0}s", Double(millis) / 1000) }
        return span(Double(millis) / 1000)
    }

    /// The home folder as `~`.
    static func folder(_ path: String, home: String) -> String {
        guard !home.isEmpty, path == home || path.hasPrefix(home + "/") || path.hasPrefix(home + "\\")
        else { return path }
        return "~" + path.dropFirst(home.count)
    }

    /// A folder by its own name, and the home folder as "~".
    static func lastPart(_ path: String, home: String = "") -> String {
        let trimmed = path.hasSuffix("/") && path.count > 1 ? String(path.dropLast()) : path
        if !home.isEmpty, trimmed == home { return "~" }
        return trimmed.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? trimmed
    }

    static func size(_ bytes: UInt64) -> String {
        Int64(clamping: bytes).formatted(.byteCount(style: .file))
    }

    static func os(_ os: Os) -> String {
        switch os {
        case .mac: "macOS"
        case .linux: "Linux"
        case .windows: "Windows"
        case .other: "Computer"
        }
    }
}

extension Session {
    var signal: Signal {
        // A program that waits for a password waits for the person, whatever else it does.
        if password != nil { return .needsYou }
        return switch state {
        case .needsYou: .needsYou
        case .working: .working
        case .finished(_, let failed): failed ? .failed : .finished
        case .idle, .unknown: .idle
        }
    }

    /// The word at the end of a row: "Working 12 min".
    func stateWords(now: Date = .now) -> String {
        if password != nil { return "Needs you" }
        return switch state {
        case .needsYou: "Needs you"
        case .working(let since): "Working \(Words.span(now.timeIntervalSince(since.date)))"
        case .finished(let at, let failed): "\(failed ? "Failed" : "Done") \(Words.ago(at, now: now))"
        case .idle: isAgent ? "Ready" : "Idle"
        case .unknown: ""
        }
    }

    /// The same without how long, for where nothing counts on.
    var stateWord: String {
        switch signal {
        case .needsYou: "Needs you"
        case .working: "Working"
        case .finished: "Done"
        case .failed: "Failed"
        case .idle, .offline: state == .unknown ? "" : isAgent ? "Ready" : "Idle"
        }
    }

    var isAgent: Bool { kind == .agent }

    /// What tells one at rest from the next in its folder: the last command in a shell, and of an agent the
    /// question that its reply ended on or the last message to it. Empty for anything else, and from a
    /// computer that doesn't send it.
    var quietLine: String {
        switch state {
        case .idle, .finished: detail
        default: ""
        }
    }

    /// What it is called in a list. Where a shell waits for a command, computers up to version 0.1.1968 send
    /// the shell's own name, which says nothing to most people. Once those are gone, the title is enough.
    var displayName: String {
        let runs = switch state {
        case .working, .needsYou: true
        default: false
        }
        if app == "shell", title.isEmpty || !runs { return "Terminal" }
        return title.isEmpty ? "Session" : title
    }
}

extension MachineLink {
    var isConnected: Bool { self == .connected }
}

extension Attachment {
    /// How it appears inside the text.
    var token: String { "[\(name)]" }
}

extension MachineCard {
    /// This phone was removed there, so nothing that it last showed counts any more.
    var gone: Bool { if case .removed = link { true } else { false } }
    /// What waits for the person. A page that somebody opened to read doesn't.
    var waits: [Ask] { asks.filter { $0.page == nil } }
    /// It was there and doesn't answer now.
    var asleep: Bool { if case .away = link { true } else { false } }
    /// What it shows can be acted on now.
    var live: Bool {
        switch link {
        case .connected, .connecting, .offline: true
        default: false
        }
    }
}

/// A page of a program that somebody opened to read.
struct Page {
    let name: String
    let rows: [String]
    let keys: [String]
    /// Which picture of the screen it is.
    let seen: UInt64
}

extension Ask {
    var page: Page? {
        guard case .inTerminal(_, let rows, let keys, let seen, let name?) = what else { return nil }
        return Page(name: name, rows: rows, keys: keys, seen: seen)
    }
}
