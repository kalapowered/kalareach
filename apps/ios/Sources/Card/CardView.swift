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
        .onScrollGeometryChange(for: Bool.self) { scroll in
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
            Text(whole.text)
                .font(Type.body)
                .foregroundStyle(.ink)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityIdentifier("card-text")
        } else if whole.lines.isEmpty && whole.changed.isEmpty {
            Text(whole.text)
                .font(Type.mono)
                .foregroundStyle(Color.blockText)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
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
            if !whole.lines.isEmpty { change(whole.lines) }
        }
        if waits && !whole.allow && whole.question.isEmpty {
            Text("Not all of it can be shown here")
                .font(Type.noteStrong)
                .foregroundStyle(.amberText)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    /// The lines of a change, as the app draws them: what comes on green, what goes on red.
    private func change(_ lines: [String]) -> some View {
        // Not a lazy stack: the end counts as shown only if every line above it was laid out.
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(lines.enumerated()), id: \.offset) { _, line in row(line) }
        }
        .padding(.vertical, 6)
        .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
        .clipShape(RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
        .accessibilityIdentifier("card-change")
    }

    @ViewBuilder
    private func row(_ line: String) -> some View {
        let added = line.hasPrefix("+")
        let removed = line.hasPrefix("-")
        if added || removed {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(added ? "+" : "−").foregroundStyle(added ? Color.ok : Color.danger)
                let text = String(line.dropFirst())
                Text(text.isEmpty ? " " : text)
                    .foregroundStyle(.ink)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }
            .font(Type.monoSmall)
            .padding(.horizontal, Space.xs)
            .background((added ? Color.ok : Color.danger).opacity(0.12), in: Rectangle())
        } else {
            // The file that the lines below are in.
            Text(line)
                .font(Type.monoSmall.weight(.semibold))
                .foregroundStyle(.inkSecond)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, Space.xs)
                .padding(.top, 6)
        }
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
