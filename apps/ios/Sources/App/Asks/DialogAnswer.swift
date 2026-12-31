// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A dialog that only the program's screen shows. With a numbered menu: the dialog's own words, and a
// button for each choice; the screen and its other keys are behind "More". Without one: its rows as
// they stand, and a button for each key. The card stays until the screen is back to normal.

import SwiftUI

struct DialogAnswer: View {
    /// The computer whose screen it is.
    let machine: String
    /// What the card says above it.
    let title: String
    let rows: [String]
    let keys: [String]
    /// Which picture of the screen `rows` is.
    let seen: UInt64
    var openTerminal: (() -> Void)? = nil
    /// The same dialog asks something else now, and that begins at the card's start.
    let next: () -> Void
    /// Presses one key on the computer. It fails when the screen is no longer the one shown here.
    let press: (String) async throws -> Void

    @Environment(\.dynamicTypeSize) private var type
    @Environment(\.verticalSizeClass) private var tall
    @State private var height: CGFloat = 0
    @State private var menuTop: CGFloat = 0
    @State private var cursorEnd: CGFloat = 0
    @State private var position = ScrollPosition(edge: .bottom)
    @State private var sending: String?
    @State private var failure: String?
    /// Off for a moment after the screen shows something else: a key is for what was read.
    @State private var still = true
    /// A numbered menu shows its choices; this shows the screen and the other keys as well.
    @State private var more = false
    @State private var wordsHeight: CGFloat = 0
    /// Words that don't fit the card were scrolled to their start.
    @State private var scrolled = false
    @State private var readAll = false
    @State private var copied: String?
    @State private var web: WebTarget?

    var body: some View {
        let choices = menuChoices(rows: rows, keys: keys)
        let numbered = !choices.isEmpty
        let others = keys.filter { key in !choices.contains { $0.key == key } }
        let words = numbered ? self.words(above: menuRow ?? rows.count) : ""
        // A choice is taken by somebody who had all of the question before them.
        let read = words.isEmpty || wordsHeight > 0 && wordsHeight <= window || readAll
        VStack(alignment: .leading, spacing: Space.s) {
            if numbered {
                if !words.isEmpty { question(words) }
                if !read, wordsHeight > 0 {
                    Text("Scroll up to read it all first")
                        .font(Type.noteStrong)
                        .foregroundStyle(.amberText)
                        .accessibilityIdentifier("ask-cut")
                }
            } else if !rows.isEmpty {
                // A menu without numbers is read on the screen itself: its choices come into view.
                let shown = unframed
                screen(shown, wraps: true, menu: cursorMenu(in: shown), thirds: 1, id: "ask-rows")
            }
            ForEach(Array(codes.enumerated()), id: \.offset) { codeRow($1) }
            // Each picture of the screen has buttons of its own: a finger that went down on the one
            // before doesn't answer this one.
            VStack(spacing: Space.xs) {
                ForEach(choices, id: \.key) { button($0).disabled(!read).opacity(read ? 1 : Self.unread) }
                if !numbered { keypad(others, menu: false, read: true) }
            }
            .id(seen)
            .allowsHitTesting(still)
            if numbered {
                if more {
                    screen(rows, wraps: false, menu: menuRow.map { ($0, $0) }, thirds: 2, id: "ask-screen")
                    keypad(others, menu: true, read: read).id(seen).allowsHitTesting(still)
                } else {
                    Button("More") { more = true }
                        .buttonStyle(.plainLink)
                        .accessibilityIdentifier("more-keys")
                }
            }
            if let failure {
                Label(failure, systemImage: "exclamationmark.triangle")
                    .font(Type.noteStrong)
                    .foregroundStyle(.danger)
                    .accessibilityIdentifier("answer-failed")
            }
            if let openTerminal, !numbered || more {
                Button("Open Terminal", action: openTerminal)
                    .buttonStyle(.plainLink)
                    .accessibilityIdentifier("ask-terminal")
            }
        }
        .opensLinks(of: machine, web: $web)
        .sensoryFeedback(.success, trigger: copied) { _, now in now != nil }
        .task(id: copied) {
            guard copied != nil else { return }
            do { try await Task.sleep(for: .seconds(2)) } catch { return }
            copied = nil
        }
        // What was said about the screen before is over once it shows something else.
        .onChange(of: seen) { _, _ in failure = nil }
        .onChange(of: [title, words]) { _, _ in
            scrolled = false
            readAll = false
            next()
        }
        .task(id: seen) {
            still = false
            do { try await Task.sleep(for: .milliseconds(400)) } catch { return }
            still = true
        }
    }

    /// On its side a phone shows less of the card than that, and then the end of what is in here could
    /// stay below its edge.
    private var window: CGFloat { tall == .compact ? 120 : type.isAccessibilitySize ? 240 : 200 }

    /// How pale a choice or a key is that waits until the question is read.
    private static let unread = 0.5

    /// One-time codes that stand alone on their rows, as in "ABCD-12345": they are typed elsewhere.
    private var codes: [String] {
        rows.map { Ansi.plain($0).trimmingCharacters(in: CharacterSet(charactersIn: " │┃║")) }
            .filter { $0.wholeMatch(of: /[A-Z0-9]{4,8}(-[A-Z0-9]{4,8}){1,2}/) != nil }
    }

    private func codeRow(_ code: String) -> some View {
        Button {
            UIPasteboard.general.string = code
            copied = code
        } label: {
            Beside(alignment: .center) {
                // Smaller before it breaks: it is typed letter by letter.
                Text(code).font(.system(.title3, design: .monospaced).weight(.semibold)).foregroundStyle(.ink)
                    .lineLimit(1).minimumScaleFactor(0.5).barSize()
            } second: {
                Text(copied == code ? "Copied" : "Copy").font(Type.secondStrong).foregroundStyle(.sageText)
            }
            .padding(.horizontal, Space.s)
            .padding(.vertical, Space.xxs)
            .frame(minHeight: 46)
            .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
        }
        .buttonStyle(PressStyle(scale: 0.99))
        .accessibilityIdentifier("copy-code")
    }

    /// The row that the menu's first choice stands on.
    private var menuRow: Int? {
        rows.lastIndex { row in
            let words = row.drop { $0.isWhitespace || "│┃║❯›▶".contains($0) }
            return words.prefixMatch(of: /1[.)]\s/) != nil
        }
    }

    /// For a menu without numbers, such as a list of themes: the row where the block of
    /// lines with the cursor starts, and the cursor's own.
    private func cursorMenu(in rows: [String]) -> (start: Int, cursor: Int)? {
        let lines = rows.map { $0.trimmingCharacters(in: CharacterSet(charactersIn: " │┃║")) }
        guard let cursor = lines.lastIndex(where: { $0.hasPrefix("❯ ") || $0.hasPrefix("› ") }) else { return nil }
        var start = cursor
        while start > 0, !lines[start - 1].isEmpty { start -= 1 }
        return (start, cursor)
    }

    /// The screen without the frames drawn around it: a row that wraps would break its frame.
    private var unframed: [String] {
        rows.filter { row in
            let line = row.filter { !" │┃║".contains($0) }
            return line.isEmpty || !line.allSatisfy { "─━═╌╭╮╰╯┌┐└┘├┤▔▁".contains($0) }
        }
        .map { row in
            let inside = row.drop { $0 == " " }
            let side = inside.first.map { "│┃║".contains($0) } == true
            let line = side ? row.prefix(row.count - inside.count) + " " + inside.dropFirst() : row[...]
            return String(line.reversed().drop { " │┃║".contains($0) }.reversed())
        }
    }

    /// What stands above the menu, as words: the frames and rules drawn around them say nothing.
    /// Every row with words stays. Where a dialog begins is not for the phone to guess: a cut could
    /// lose its title, or the price of what Enter buys.
    private func words(above menu: Int) -> String {
        var lines: [String] = []
        for row in rows[..<menu] {
            let line = row.trimmingCharacters(in: CharacterSet(charactersIn: " │┃║"))
            let rule = !line.isEmpty && line.allSatisfy { "─━═╌╭╮╰╯┌┐└┘├┤▔▁ -".contains($0) }
            // One blank row stands for a run of them, and none leads.
            if rule || line.isEmpty && lines.last?.isEmpty != false { continue }
            lines.append(line)
        }
        while lines.last?.isEmpty == true { lines.removeLast() }
        return lines.joined(separator: "\n")
    }

    /// It opens at the end, which is what stands next to the choices.
    private func question(_ words: String) -> some View {
        ScrollView {
            Text(Links.linked(AttributedString(words)))
                .textSelection(.enabled)
                .font(Type.second)
                .codeSize()
                .foregroundStyle(.inkSecond)
                .frame(maxWidth: .infinity, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { wordsHeight = $0 }
        }
        .defaultScrollAnchor(.bottom)
        .scrollBounceBehavior(.basedOnSize)
        .fadingEdges()
        .onScrollPhaseChange { _, phase, context in
            if phase != .idle { scrolled = true }
            if scrolled, context.geometry.visibleRect.minY < 1 { readAll = true }
        }
        // Where it stands before anyone scrolled says nothing about what was read.
        .onScrollGeometryChange(for: Bool.self) { @Sendable scroll in scroll.visibleRect.minY < 1 } action: { _, atStart in
            if scrolled, atStart { readAll = true }
        }
        .frame(height: min(wordsHeight == 0 ? 80 : wordsHeight, window))
        // Other words stand at their own end, wherever the ones before were left.
        .id(words)
        .accessibilityIdentifier("ask-rows")
    }

    /// Where these rows are all that says what is asked, a long one wraps, so that nothing of it is
    /// off to the side. Behind "More" they line up as on the screen, and a long one scrolls sideways.
    /// `menu` is the row where a menu starts, to stand so many thirds down, and the row that stays in
    /// view however long the menu is.
    private func screen(
        _ rows: [String], wraps: Bool, menu: (start: Int, cursor: Int)?, thirds: CGFloat, id: String
    ) -> some View {
        ScrollView(wraps ? .vertical : [.horizontal, .vertical]) {
            Text(Links.linked(Ansi.attributed(rows.joined(separator: "\n"))))
                .textSelection(.enabled)
                .fixedSize(horizontal: !wraps, vertical: true)
                // How far down the menu starts and its cursor stands, whatever wraps above them.
                .background(alignment: .topLeading) {
                    if let menu {
                        part(rows[..<menu.start], wraps: wraps) { menuTop = $0 }
                        part(rows[...menu.cursor], wraps: wraps) { cursorEnd = $0 }
                    }
                }
                .font(Type.monoNote)
                .barSize()
                .foregroundStyle(Color.blockText)
                .tint(Color.blockText)
                .frame(maxWidth: wraps ? .infinity : nil, alignment: .leading)
                .padding(Space.s)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
        }
        // What is asked stands at the end.
        .defaultScrollAnchor(.bottomLeading)
        .scrollPosition($position)
        .onChange(of: [height, menuTop, cursorEnd], initial: true) {
            if menu != nil { reveal(thirds: thirds) }
        }
        .scrollBounceBehavior(.basedOnSize, axes: [.horizontal, .vertical])
        .fadingEdges()
        .frame(height: min(height == 0 ? 80 : height, window))
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.block, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
        .accessibilityIdentifier(id)
    }

    /// What is asked stands above its menu, so the menu's start goes no higher than that, however
    /// much follows it.
    private func reveal(thirds: CGFloat) {
        guard height > window else { return }
        let placed = menuTop + Space.s - window * thirds / 3
        let cursorInView = cursorEnd + Space.s - window
        position.scrollTo(y: min(max(0, placed, cursorInView), height - window))
    }

    /// Measures some of the rows where the text of all of them stands.
    private func part(_ rows: ArraySlice<String>, wraps: Bool, _ found: @escaping (CGFloat) -> Void) -> some View {
        Text(rows.joined(separator: "\n"))
            .fixedSize(horizontal: !wraps, vertical: true)
            .hidden()
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { found(rows.isEmpty ? 0 : $0) }
    }

    /// A choice of the menu, by its words; it presses the digit that stands before it on the screen.
    private func button(_ choice: MenuChoice) -> some View {
        pressable(choice.key, shape: RoundedRectangle(cornerRadius: Radius.small, style: .continuous)) {
            VStack(alignment: .leading, spacing: 1) {
                Text(choice.label).font(Type.secondStrong)
                if !choice.detail.isEmpty {
                    Text(choice.detail).font(Type.note).foregroundStyle(.inkThird)
                }
            }
            .multilineTextAlignment(.leading)
            .foregroundStyle(.ink)
            .asWritten()
            // As large as the words of any other button: larger, "(recommended)" breaks in two.
            .dynamicTypeSize(...DynamicTypeSize.accessibility3)
            .padding(.horizontal, Space.s)
            .padding(.vertical, Space.xs)
            .frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
            .opacity(sending == choice.key ? 0 : 1)
            .overlay { if sending == choice.key { ProgressView().tint(Color.ink) } }
            .background(Color.fillStrong, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
        }
        .accessibilityIdentifier("key-\(choice.key)")
    }

    /// In one row when they fit, else in rows by what they do, the keys that answer last. In the same
    /// order whatever the computer names first, so that a key is where it was. Under a menu's choices
    /// they are smaller and none stands out, and only those that move or leave work before the question
    /// is read: any other can take a choice.
    private func keypad(_ keys: [String], menu: Bool, read: Bool) -> some View {
        let sorted = keys.sorted { Self.place($0) < Self.place($1) }
        let groups = [0..<102, 102..<108, 108..<200]
            .map { places in sorted.filter { places.contains(Self.place($0)) } }
            .filter { !$0.isEmpty }
        return ViewThatFits(in: .horizontal) {
            // More than five crowd each other, even where they would just fit.
            if sorted.count <= 5 { HStack(spacing: Space.xs) { row(sorted, menu: menu, read: read) } }
            VStack(spacing: Space.xs) {
                ForEach(groups, id: \.self) { keys in HStack(spacing: Space.xs) { row(keys, menu: menu, read: read) } }
            }
            // A dozen letters, as git asks for each part of a change.
            FlowLayout(spacing: Space.xs) {
                ForEach(groups, id: \.self) { row($0, menu: menu, read: read).fixedSize() }
            }
        }
        .barSize()
    }

    private static let harmless: Set = ["up", "down", "left", "right", "tab", "esc", "ctrl+c"]

    private func row(_ keys: [String], menu: Bool, read: Bool) -> some View {
        ForEach(keys, id: \.self) { name in
            let (label, spoken) = Self.words(name)
            let enter = name == "enter" && !menu
            let waits = !read && !Self.harmless.contains(name)
            let side = type.isAccessibilitySize ? Space.xs : Space.xxs
            pressable(name, shape: Capsule()) {
                ZStack {
                    // Wide enough for a finger where the word is short. A minimum on the frame below
                    // would let a full row squeeze "Space" out of its shape.
                    Color.clear.frame(width: 48 - 2 * side, height: 0)
                    if sending == name {
                        ProgressView().tint(enter ? Color.onSage : Color.ink)
                    } else {
                        // Never cut: a key that says "Sp..." says nothing.
                        Text(label).lineLimit(1).fixedSize()
                    }
                }
                .font(Type.button)
                .foregroundStyle(enter ? Color.onSage : Color.ink)
                .padding(.horizontal, side)
                .frame(maxWidth: .infinity, minHeight: menu ? 44 : 48)
                .background(enter ? Color.sageFill : Color.fillStrong, in: Capsule())
            }
            .disabled(waits)
            .opacity(waits ? Self.unread : 1)
            .accessibilityLabel(spoken)
            .accessibilityIdentifier("key-\(name)")
        }
    }

    private func pressable<Label: View>(
        _ name: String, shape: some Shape, @ViewBuilder label: () -> Label
    ) -> some View {
        Button {
            send(name)
        } label: {
            label().contentShape(shape)
        }
        .buttonStyle(PressStyle(scale: 0.97))
        // One key at a time: the next is for the screen that this one leaves behind.
        .disabled(sending != nil && sending != name)
        .opacity(sending != nil && sending != name ? 0.4 : 1)
        .allowsHitTesting(sending == nil)
    }

    /// Digits, then y and n, the arrows, and the keys that answer last.
    private static func place(_ key: String) -> Int {
        let order = ["y", "n", "up", "down", "left", "right", "tab", "space", "esc", "ctrl+c", "enter"]
        if let number = Int(key) { return number }
        return order.firstIndex(of: key).map { 100 + $0 } ?? 99
    }

    private static func words(_ key: String) -> (String, String) {
        switch key {
        case "up": ("↑", "Up")
        case "down": ("↓", "Down")
        case "left": ("←", "Left")
        case "right": ("→", "Right")
        case "enter": ("Enter", "Enter")
        case "esc": ("Esc", "Escape")
        case "tab": ("Tab", "Tab")
        case "space": ("Space", "Space")
        case "ctrl+c": ("Stop", "Stop")
        default: (key, key)
        }
    }

    private func send(_ name: String) {
        guard sending == nil else { return }
        sending = name
        failure = nil
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        Task {
            let tapped = ContinuousClock.now
            do {
                try await press(name)
                // Long enough that a second tap can't be taken for the first.
                try? await Task.sleep(until: tapped + .milliseconds(600))
            } catch {
                failure = Trouble.words(error)
            }
            sending = nil
        }
    }
}
