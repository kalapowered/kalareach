// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A unified diff, small: line numbers, plus and minus. Long lines scroll sideways, or wrap where
// every part of them has to be seen.

import SwiftUI

struct DiffView: View {
    let diff: String
    /// The most lines to draw.
    var most = DiffView.short
    var wraps = false

    static let short = 120
    /// Whether a view of so many lines leaves some out.
    static func isCut(_ diff: String, most: Int = short) -> Bool { parse(diff).count > most }

    private struct Line: Identifiable {
        enum Kind { case add, remove, same, gap }
        let id: Int
        let kind: Kind
        let number: Int?
        let text: String
    }

    @State private var width: CGFloat = 0

    var body: some View {
        let lines = Self.parse(diff)
        VStack(alignment: .leading, spacing: 0) {
            let rows = ForEach(lines.prefix(most)) { row($0) }
            // The card measures its few lines, which only an eager stack says rightly.
            if wraps, most > Self.short {
                // All of a long change is thousands of lines: built as they come into view.
                LazyVStack(alignment: .leading, spacing: 0) { rows }.padding(.vertical, 6)
            } else if wraps {
                VStack(alignment: .leading, spacing: 0) { rows }.padding(.vertical, 6)
            } else {
                ScrollView(.horizontal) {
                    // As wide as the longest line, so that every line's colour reaches the same place.
                    VStack(alignment: .leading, spacing: 0) { rows }
                        .padding(.vertical, 6)
                        .fixedSize(horizontal: true, vertical: false)
                }
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
                .scrollIndicators(.hidden)
                .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
                .fadingEdges()
            }
            if lines.count > most {
                Text("\(lines.count - most) more lines")
                    .font(Type.note)
                    .foregroundStyle(.inkThird)
                    .padding(Space.xs)
            }
        }
        .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
        .clipShape(RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
    }

    private func row(_ line: Line) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Text(line.number.map(String.init) ?? "")
                .foregroundStyle(.inkThird)
                .frame(minWidth: 26, alignment: .trailing)
                .accessibilityHidden(true)
            Text(line.kind == .add ? "+" : line.kind == .remove ? "−" : " ")
                .foregroundStyle(line.kind == .add ? Color.ok : Color.danger)
            Text(line.text.isEmpty ? " " : line.text)
                .foregroundStyle(line.kind == .gap ? Color.inkThird : Color.ink)
        }
        .font(Type.monoSmall)
        .lineLimit(wraps ? nil : 1)
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, Space.xs)
        .frame(minWidth: width, maxWidth: .infinity, alignment: .leading)
        // A shape of its own: without one, each row takes the corners of the card around it.
        .background(
            line.kind == .add ? Color.ok.opacity(0.12) : line.kind == .remove ? Color.danger.opacity(0.12) : .clear,
            in: Rectangle())
    }

    private static func parse(_ diff: String) -> [Line] {
        var lines: [Line] = []
        // Only a hunk header says where a line is in the file.
        var old: Int?
        var new: Int?
        var started = false
        // Only a diff with hunks has file headers. In one without, such a line is part of the change.
        let hunks = diff.hasPrefix("@@") || diff.contains("\n@@")
        // The lines that the hunk still has on each side, by its header.
        var left = 0
        var right = 0
        let all = diff.split(separator: "\n", omittingEmptySubsequences: false)
        for (i, raw) in all.enumerated() {
            let line = String(raw)
            if line.hasPrefix("@@") {
                // "@@ -12,7 +12,9 @@ fn name()"
                let parts = line.split(separator: " ")
                old = start(parts.dropFirst().first)
                new = start(parts.dropFirst(2).first)
                left = count(parts.dropFirst().first)
                right = count(parts.dropFirst(2).first)
                if started { lines.append(Line(id: lines.count, kind: .gap, number: nil, text: "⋯")) }
                started = true
            } else if hunks, line.hasPrefix("diff ") {
                // The next file. No line of a change starts like this.
                started = false
            } else if hunks, left <= 0, right <= 0, line.hasPrefix("--- "),
                i + 1 < all.count, all[i + 1].hasPrefix("+++ ") {
                // The next file of a change that has no "diff" line: its two names, after the hunk.
                started = false
            } else if !started, hunks, ["+++", "---", "index "].contains(where: line.hasPrefix) {
                continue
            } else {
                started = true
                if !line.hasPrefix("+"), !line.hasPrefix("\\") { left -= 1 }
                if !line.hasPrefix("-"), !line.hasPrefix("\\") { right -= 1 }
                append(line, &lines, &old, &new)
            }
        }
        while lines.last.map({ $0.kind == .same && $0.text.isEmpty }) == true { lines.removeLast() }
        return lines
    }

    /// How many lines a side has, the 7 of "-12,7". One when it doesn't say.
    private static func count(_ side: Substring?) -> Int {
        side.flatMap { $0.split(separator: ",").dropFirst().first }.flatMap { Int($0) } ?? 1
    }

    /// The first line of a side, "-12,7". Bounded, so that counting on from it can't overflow.
    private static func start(_ side: Substring?) -> Int? {
        side.flatMap { Int($0.dropFirst().prefix { $0 != "," }) }.map { min(max($0, 0), 1_000_000_000) }
    }

    private static func append(_ line: String, _ lines: inout [Line], _ old: inout Int?, _ new: inout Int?) {
        let id = lines.count
        switch line.first {
        case "+":
            lines.append(Line(id: id, kind: .add, number: new, text: String(line.dropFirst())))
            new? += 1
        case "-":
            lines.append(Line(id: id, kind: .remove, number: old, text: String(line.dropFirst())))
            old? += 1
        case "\\":
            break
        default:
            lines.append(Line(id: id, kind: .same, number: new, text: String(line.dropFirst())))
            old? += 1
            new? += 1
        }
    }
}
