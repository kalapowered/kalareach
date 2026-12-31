// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// All of an ask in the app's look: the whole command, every line of a change, or the whole question.
// Who asks, and what for, is in the system's words below it.

import SwiftUI

struct CardView: View {
    let whole: Whole
    /// The buttons that answer come once the end has been on the screen.
    let waits: Bool
    /// How wide the card is, and the most height that it takes. While iOS opens it, it has other sizes for a
    /// moment, and what fits in those nobody has seen.
    let wide: CGFloat
    let most: CGFloat
    /// The system's words, the card and the buttons are all on the screen at once. With large text they are
    /// not: the system scrolls them, and the card can't know what of it shows. Then a tap at its end says so.
    let fits: Bool
    /// The end has been on the screen.
    let seen: () -> Void
    /// How tall all of it is.
    let tall: (CGFloat) -> Void

    /// The words, broken into lines for this width. Made once.
    private let long: LongText

    init(
        whole: Whole, waits: Bool, wide: CGFloat, most: CGFloat, fits: Bool,
        seen: @escaping () -> Void, tall: @escaping (CGFloat) -> Void
    ) {
        (self.whole, self.waits, self.wide, self.most, self.fits) = (whole, waits, wide, most, fits)
        (self.seen, self.tall) = (seen, tall)
        long = Self.long(whole, width: wide - 2 * Space.m)
    }

    @State private var atEnd = false
    @State private var moving = false
    @State private var end = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.s) {
                words
                if waits, !fits, !end, answers {
                    Button(asks ? "Show the answers" : "Show Allow") { finish() }
                        .font(Type.noteStrong)
                        .multilineTextAlignment(.center)
                        .foregroundStyle(.amberText)
                        .frame(maxWidth: .infinity, minHeight: 44)
                        .background(Color.fillStrong, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
                        .buttonStyle(.plain)
                }
            }
            .padding(Space.m)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { tall($0) }
        }
        .scrollBounceBehavior(.basedOnSize)
        .onScrollGeometryChange(for: Bool.self) { @Sendable [wide, most] scroll in
            // Not before the words are laid out.
            scroll.contentSize.height > 2 * Space.m && abs(scroll.containerSize.width - wide) < 1
                && scroll.containerSize.height > 2 * Space.m && scroll.containerSize.height <= most + 1
                && scroll.visibleRect.maxY >= scroll.contentSize.height - Space.m
        } action: { _, now in atEnd = now }
        .onScrollPhaseChange { _, phase in moving = phase != .idle }
        // The end stands there for a moment, and no finger moves it: another button makes the card jump
        // up, which under a finger would pull the end out of sight again.
        .task(id: atEnd && !moving) {
            guard fits, atEnd, !moving, !end else { return }
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled else { return }
            finish()
        }
        .fadingEdges()
        .overlay(alignment: .bottom) {
            if waits, !end, !atEnd, answers {
                more(asks ? "Scroll to the end to answer" : "Scroll to the end to allow")
                    .transition(.opacity)
            }
        }
        .animation(Motion.either(Motion.fade, reduce: reduceMotion), value: end || atEnd)
        .background(Color.ground)
    }

    private var asks: Bool { !whole.question.isEmpty }
    private var answers: Bool { whole.allow || asks }

    private func finish() {
        end = true
        seen()
    }

    @ViewBuilder
    private var words: some View {
        if !whole.folder.isEmpty {
            Text(whole.folder)
                .font(Type.monoSmall)
                .foregroundStyle(.inkThird)
                .fixedSize(horizontal: false, vertical: true)
        }
        if !whole.question.isEmpty {
            long.accessibilityIdentifier("card-text")
            ForEach(whole.choices.filter { !$0.detail.isEmpty }, id: \.id) { choice in
                VStack(alignment: .leading, spacing: Space.xxs) {
                    Text(choice.name)
                        .font(Type.noteStrong)
                        .foregroundStyle(.ink)
                    Text(choice.detail)
                        .font(Type.note)
                        .foregroundStyle(.inkSecond)
                }
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityElement(children: .combine)
            }
        } else if whole.lines.isEmpty && whole.changed.isEmpty {
            long
                .padding(Space.s)
                .background(Color.block, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
                .accessibilityIdentifier("card-text")
        } else {
            VStack(alignment: .leading, spacing: Space.xxs) {
                if !whole.text.isEmpty {
                    Text(whole.text)
                        .font(Type.mono)
                        .foregroundStyle(.ink)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text(whole.changed)
                    .font(Type.noteStrong)
                    .foregroundStyle(.inkSecond)
            }
            if !whole.lines.isEmpty {
                long
                    .padding(.vertical, 6)
                    .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
                    .clipShape(RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
                    .accessibilityIdentifier("card-change")
            }
        }
        if waits && !whole.allow && whole.question.isEmpty {
            Text("Not all of it can be shown here")
                .font(Type.noteStrong)
                .foregroundStyle(.amberText)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private static func long(_ whole: Whole, width: CGFloat) -> LongText {
        if !whole.question.isEmpty {
            let font = UIFont.preferredFont(forTextStyle: .body)
            let lines = LongText.broken(whole.text, font: font, width: width)
            return LongText(rows: lines.map { .init(text: $0) }, font: font, spoken: whole.text)
        }
        guard !whole.lines.isEmpty else {
            let font = LongText.mono(.subheadline)
            let lines = LongText.broken(whole.text, font: font, width: width - 2 * Space.s)
            return LongText(rows: lines.map { .init(text: $0, ink: .blockText) }, font: font, spoken: whole.text)
        }
        // As the app draws a change: what comes on green, what goes on red.
        let font = LongText.mono(.caption1)
        let edge = LongText.edge(font)
        let rows = whole.lines.flatMap { line -> [LongText.Row] in
            let added = line.hasPrefix("+")
            guard added || line.hasPrefix("-") else {
                // The file that the lines below are in.
                return LongText.broken(line, font: font, width: width - edge - Space.xs)
                    .map { .init(text: $0, ink: .inkSecond) }
            }
            let paint = (added ? Color.ok : Color.danger).opacity(0.12)
            let text = String(line.dropFirst())
            var rows = LongText.broken(text.isEmpty ? " " : text, font: font, width: width - edge - Space.xs)
                .map { LongText.Row(text: $0, paint: paint) }
            rows[0].mark = added ? "+" : "−"
            return rows
        }
        return LongText(rows: rows, font: font, edge: edge, spoken: whole.lines.joined(separator: "\n"))
    }

    private func more(_ text: String) -> some View {
        Text(text)
            .font(Type.noteStrong)
            // It lies over the words, so it doesn't grow with them for ever.
            .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
            .foregroundStyle(.amberText)
            .padding(.horizontal, Space.s)
            .padding(.vertical, 6)
            .background(Color.fillStrong, in: Capsule())
            .padding(.bottom, Space.xs)
            .allowsHitTesting(false)
    }
}
