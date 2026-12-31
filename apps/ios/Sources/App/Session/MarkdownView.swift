// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the agent wrote, as Markdown. Foundation parses it; this draws its blocks: headings, lists,
// code, tables and quotes. An unfinished block reads as what it will become.

import SwiftUI

struct MarkdownView: View {
    let text: String
    var writing = false
    /// Code and tables wrap: what is there to be allowed must not run out of view at the side.
    var whole = false
    /// Words that weren't said to the person, in a grey box: a shade back, and code stands out of the grey.
    var quiet = false

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            ForEach(Markdown.blocks(text, codeOn: ground)) { MarkdownBlock(block: $0, whole: whole, quiet: quiet) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .foregroundStyle(quiet ? AnyShapeStyle(Color.inkSecond) : AnyShapeStyle(.foreground))
        .tint(Color.sageText)
        .textSelection(.enabled)
    }

    private var ground: Color { quiet ? .ground : .fill }
}

/// A paragraph, a heading, an item of a list, a table.
struct MarkdownBlock: View {
    let block: Markdown.Block
    var whole = false
    var quiet = false

    private var ground: Color { quiet ? .ground : .fill }

    var body: some View {
        switch block.what {
        case .paragraph(let text):
            Text(text).font(Type.body)
        case .heading(let level, let text):
            Text(text)
                .font(level == 1 ? .title3.weight(.bold) : level == 2 ? .headline : .subheadline.weight(.bold))
                .padding(.top, Space.xxs)
                .accessibilityAddTraits(.isHeader)
        case .code(let code):
            CodeBlock(code: code, whole: whole, ground: ground)
        case .item(let marker, let depth, let text):
            HStack(alignment: .firstTextBaseline, spacing: Space.xs) {
                Group {
                    if case .task(let done) = marker {
                        Image(systemName: done ? "checkmark.square.fill" : "square")
                            .foregroundStyle(done ? Color.sage : Color.inkThird)
                    } else {
                        Text(marker.sign).monospacedDigit().foregroundStyle(.inkThird)
                    }
                }
                .font(Type.body)
                .frame(minWidth: 16, alignment: .trailing)
                Text(text).font(Type.body).frame(maxWidth: .infinity, alignment: .leading)
            }
            // However deep a list goes, its words stay on the phone.
            .padding(.leading, CGFloat(min(depth, 5)) * 20)
            .accessibilityElement(children: .combine)
            .accessibilityLabel(
                Text(verbatim: "\(marker == .task(done: true) ? "Done" : "To do"): \(String(text.characters))"),
                isEnabled: marker.isTask)
        case .quote(let text):
            Text(text)
                .font(Type.body)
                .foregroundStyle(.inkSecond)
                .padding(.leading, Space.s)
                .overlay(alignment: .leading) { Capsule().fill(Color.line).frame(width: 3) }
        case .rule:
            Rectangle().fill(Color.line).frame(height: 0.66).padding(.vertical, Space.xxs)
        case .table(let rows):
            TableBlock(rows: rows, whole: whole, ground: ground, ink: quiet ? .inkSecond : .ink)
        }
    }
}

/// What is wider than the page scrolls sideways, unless it is to wrap.
private struct Sideways<Content: View>: View {
    let wraps: Bool
    @ViewBuilder var content: Content

    var body: some View {
        if wraps {
            content
        } else {
            ScrollView(.horizontal) { content }
                .scrollIndicators(.hidden)
                .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
                .fadingEdges()
        }
    }
}

private struct CodeBlock: View {
    let code: String
    let whole: Bool
    let ground: Color

    var body: some View {
        Sideways(wraps: whole) {
            Text(code)
                .font(Type.monoNote)
                .fixedSize(horizontal: !whole, vertical: true)
                .codeSize()
                .padding(Space.s)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(ground, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
        .contextMenu {
            Button("Copy", systemImage: "doc.on.doc") { UIPasteboard.general.string = code }
        }
    }
}

private struct TableBlock: View {
    let rows: [[AttributedString]]
    let whole: Bool
    let ground: Color
    let ink: Color
    @Environment(\.dynamicTypeSize) private var type

    var body: some View {
        Group {
            // Columns that share the width of a phone would break every word of very large text.
            if whole, type.isAccessibilitySize, rows.count > 1 { list } else { grid }
        }
        .background(ground, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
    }

    /// Row by row, each value under the name of its column.
    private var list: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            ForEach(rows.indices.dropFirst(), id: \.self) { row in
                VStack(alignment: .leading, spacing: Space.xxs) {
                    ForEach(0..<max(rows[0].count, rows[row].count), id: \.self) { column in
                        if rows[0].indices.contains(column) {
                            Text(rows[0][column]).font(Type.noteStrong).foregroundStyle(.inkSecond)
                        }
                        if rows[row].indices.contains(column) {
                            Text(rows[row][column]).font(Type.note).foregroundStyle(ink)
                        }
                    }
                }
                if row < rows.count - 1 { Rectangle().fill(Color.line).frame(height: 0.66) }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(Space.s)
    }

    private var grid: some View {
        Sideways(wraps: whole) {
            Grid(alignment: .leading, horizontalSpacing: Space.m, verticalSpacing: 6) {
                ForEach(rows.indices, id: \.self) { row in
                    GridRow {
                        ForEach(rows[row].indices, id: \.self) { column in
                            Text(rows[row][column])
                                .font(row == 0 ? Type.noteStrong : Type.note)
                                .foregroundStyle(row == 0 ? Color.inkSecond : ink)
                        }
                    }
                    if row == 0 {
                        Rectangle().fill(Color.line).frame(height: 0.66).gridCellUnsizedAxes(.horizontal)
                    }
                }
            }
            .padding(Space.s)
        }
    }
}

enum Markdown {
    /// Some of it would not be seen once it is drawn: where a link leads, a note, a stroke of a Windows path.
    /// The numbers of a list and the language of a code block are drawn or say nothing.
    static func hides(_ source: String) -> Bool {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .full, failurePolicy: .returnPartiallyParsedIfPossible)
        guard let parsed = try? AttributedString(markdown: source, options: options) else { return false }
        let kept = { (text: String) in text.filter { $0.isLetter || $0.isNumber || "/\\_".contains($0) } }
        let said = source.replacing(/(?m)^[\s>]*(?:(?:[-*+]\s+)?\d+[.)](?=\s)|(?:```|~~~).*$)/, with: "")
        return kept(said) != kept(String(parsed.characters))
    }

    /// What stands before an item of a list.
    enum Marker: Equatable {
        case bullet
        case number(Int)
        case task(done: Bool)
        /// A further paragraph of the same item.
        case none

        var sign: String {
            switch self {
            case .bullet: "•"
            case .number(let number): "\(number)."
            case .task, .none: ""
            }
        }
        var isTask: Bool { if case .task = self { true } else { false } }
    }

    struct Block: Identifiable {
        enum What {
            case paragraph(AttributedString)
            case heading(Int, AttributedString)
            case code(String)
            case item(marker: Marker, depth: Int, AttributedString)
            case quote(AttributedString)
            case rule
            case table([[AttributedString]])
        }
        let id: Int
        var what: What
    }

    static func blocks(_ source: String, codeOn ground: Color) -> [Block] {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .full, failurePolicy: .returnPartiallyParsedIfPossible)
        guard var parsed = try? AttributedString(markdown: source, options: options) else {
            return [Block(id: 0, what: .paragraph(AttributedString(source)))]
        }
        for run in parsed.runs where run.inlinePresentationIntent?.contains(.code) == true {
            parsed[run.range].font = Type.monoNote
            parsed[run.range].backgroundColor = ground
            parsed[run.range].languageIdentifier = Type.unhyphenated
        }

        Links.link(&parsed)

        var blocks: [Block] = []
        /// The block that the last run went into.
        var last: Int?
        var listed: Set<Int> = []
        var table: [[AttributedString]] = []
        var tableID: Int?

        func closeTable() {
            if tableID != nil { blocks.append(Block(id: blocks.count, what: .table(table))) }
            table = []
            tableID = nil
        }

        for run in parsed.runs {
            let parts = run.presentationIntent?.components ?? []
            // Foundation makes a space of a single line break. The agents' own terminals keep it, and
            // so does this, but in a heading.
            let broken = run.inlinePresentationIntent?.contains(.softBreak) == true
                && !parts.contains { if case .header = $0.kind { true } else { false } }
            let text = broken ? AttributedString("\n") : AttributedString(parsed[run.range])

            if let owner = parts.first(where: { if case .table = $0.kind { true } else { false } }) {
                if owner.identity != tableID {
                    closeTable()
                    tableID = owner.identity
                }
                var row = 0
                var column = 0
                for part in parts {
                    if case .tableRow(let index) = part.kind { row = index }
                    if case .tableCell(let index) = part.kind { column = index }
                }
                while table.count <= row { table.append([]) }
                while table[row].count <= column { table[row].append(AttributedString()) }
                table[row][column] += text
                last = nil
                continue
            }
            closeTable()

            let identity = parts.first?.identity ?? -1
            if identity == last, let i = blocks.indices.last {
                blocks[i].what = appending(text, to: blocks[i].what)
                continue
            }
            last = identity

            var what = Block.What.paragraph(text)
            let item = parts.first { if case .listItem = $0.kind { true } else { false } }
            for part in parts {
                switch part.kind {
                case .header(let level): what = .heading(level, text)
                case .codeBlock: what = .code(trimmed(String(text.characters)))
                case .blockQuote: what = .quote(text)
                case .thematicBreak: what = .rule
                default: continue
                }
                break
            }
            if case .paragraph = what, let item, case .listItem(let ordinal) = item.kind {
                let depth = parts.filter { if case .listItem = $0.kind { true } else { false } }.count - 1
                let list = parts.first {
                    switch $0.kind {
                    case .orderedList, .unorderedList: true
                    default: false
                    }
                }
                var text = text
                let marker: Marker
                if listed.contains(item.identity) {
                    marker = .none
                } else if case .orderedList = list?.kind {
                    marker = .number(ordinal)
                } else if let done = takeBox(&text) {
                    marker = .task(done: done)
                } else {
                    marker = .bullet
                }
                listed.insert(item.identity)
                what = .item(marker: marker, depth: depth, text)
            }
            blocks.append(Block(id: blocks.count, what: what))
        }
        closeTable()
        return blocks
    }

    /// Takes the "[ ]" or "[x]" of a list of tasks from the start of an item, and says whether it is ticked.
    /// In code and in a link it is only what is written there.
    private static func takeBox(_ text: inout AttributedString) -> Bool? {
        guard let first = text.runs.first, first.link == nil,
              first.inlinePresentationIntent?.contains(.code) != true else { return nil }
        let start = String(text.characters.prefix(4))
        guard let box = ["[ ]": false, "[x]": true, "[X]": true][start.prefix(3).description],
              start.count == 3 || start.last?.isWhitespace == true else { return nil }
        text.removeSubrange(text.startIndex..<text.characters.index(text.startIndex, offsetBy: start.count))
        return box
    }

    private static func appending(_ text: AttributedString, to what: Block.What) -> Block.What {
        switch what {
        case .paragraph(let a): .paragraph(a + text)
        case .heading(let level, let a): .heading(level, a + text)
        case .code(let a): .code(trimmed(a + "\n" + String(text.characters)))
        case .item(let marker, let depth, let a): .item(marker: marker, depth: depth, a + text)
        case .quote(let a): .quote(a + text)
        case .rule, .table: what
        }
    }

    private static func trimmed(_ code: String) -> String {
        var code = code
        while code.hasSuffix("\n") { code.removeLast() }
        return code
    }
}
