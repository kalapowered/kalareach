// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A unified diff, small: line numbers, plus and minus, and long lines scroll sideways.

import SwiftUI

struct DiffView: View {
    let diff: String

    private struct Line: Identifiable {
        enum Kind { case add, remove, same, gap }
        let id: Int
        let kind: Kind
        let number: Int?
        let text: String
    }

    private static let most = 120
    @State private var width: CGFloat = 0

    var body: some View {
        let lines = Self.parse(diff)
        VStack(alignment: .leading, spacing: 0) {
            ScrollView(.horizontal) {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(lines.prefix(Self.most)) { row($0) }
                }
                .padding(.vertical, 6)
                // As wide as the longest line, so that every line's colour reaches the same place.
                .fixedSize(horizontal: true, vertical: false)
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
            .scrollIndicators(.hidden)
            .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
            if lines.count > Self.most {
                Text("\(lines.count - Self.most) more lines")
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
        .lineLimit(1)
        .padding(.horizontal, Space.xs)
        .frame(minWidth: width, maxWidth: .infinity, alignment: .leading)
        .background(line.kind == .add ? Color.ok.opacity(0.12) : line.kind == .remove ? Color.danger.opacity(0.12) : .clear)
    }

    private static func parse(_ diff: String) -> [Line] {
        var lines: [Line] = []
        var old = 0
        var new = 0
        var started = false
        for raw in diff.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = String(raw)
            if line.hasPrefix("@@") {
                // "@@ -12,7 +12,9 @@ fn name()"
                let parts = line.split(separator: " ")
                old = Int(parts.dropFirst().first?.dropFirst().split(separator: ",").first ?? "") ?? 0
                new = Int(parts.dropFirst(2).first?.dropFirst().split(separator: ",").first ?? "") ?? 0
                if started { lines.append(Line(id: lines.count, kind: .gap, number: nil, text: "⋯")) }
                started = true
            } else if !started {
                if line.hasPrefix("+++") || line.hasPrefix("---") || line.hasPrefix("diff ") || line.hasPrefix("index ") {
                    continue
                }
                // A diff without headers: take it as it is.
                started = true
                (old, new) = (1, 1)
                append(line, &lines, &old, &new)
            } else {
                append(line, &lines, &old, &new)
            }
        }
        while lines.last.map({ $0.kind == .same && $0.text.isEmpty }) == true { lines.removeLast() }
        return lines
    }

    private static func append(_ line: String, _ lines: inout [Line], _ old: inout Int, _ new: inout Int) {
        let id = lines.count
        switch line.first {
        case "+":
            lines.append(Line(id: id, kind: .add, number: new, text: String(line.dropFirst())))
            new += 1
        case "-":
            lines.append(Line(id: id, kind: .remove, number: old, text: String(line.dropFirst())))
            old += 1
        case "\\":
            break
        default:
            lines.append(Line(id: id, kind: .same, number: new, text: String(line.dropFirst())))
            old += 1
            new += 1
        }
    }
}
