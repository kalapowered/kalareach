// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// All of an ask in the app's look: the whole command, every line of a change, or the whole question.

import SwiftUI

struct CardView: View {
    /// "Claude Code on Studio Mac".
    let title: String
    /// The words of the notification itself, which the system cuts.
    let cut: String
    /// Nothing until it is read, and where it can't be.
    let whole: Whole?
    /// The buttons that answer come once the end has been on the screen.
    let waits: Bool
    /// The end has been on the screen.
    let seen: () -> Void
    /// How tall all of it is.
    let tall: (CGFloat) -> Void

    @State private var end = false
    @State private var moving = false
    /// The end has been on the screen, and no finger moves the words any more: another button makes the
    /// card jump up, which under a finger would pull the end out of sight again.
    private var read: Bool { end && !moving }
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.s) {
                header
                if let whole {
                    words(whole)
                } else {
                    Text(cut)
                        .font(Type.body)
                        .foregroundStyle(.ink)
                        .fixedSize(horizontal: false, vertical: true)
                }
                // Once this is on the screen, so has everything above it been.
                Color.clear
                    .frame(height: 1)
                    .onScrollVisibilityChange(threshold: 1) { visible in
                        if visible { end = true }
                    }
            }
            .padding(Space.m)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { tall($0) }
        }
        .scrollBounceBehavior(.basedOnSize)
        .onScrollPhaseChange { _, phase in moving = phase != .idle }
        .onChange(of: read) { _, read in if read { seen() } }
        .fadingEdges()
        .overlay(alignment: .bottom) {
            if waits, !end, let whole, whole.allow || !whole.question.isEmpty {
                more(whole.question.isEmpty ? "Scroll to the end to allow" : "Scroll to the end to answer")
                    .transition(.opacity)
            }
        }
        .animation(Motion.either(Motion.fade, reduce: reduceMotion), value: end)
        .background(Color.ground)
    }

    private var header: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Leaf().fill(Color.amberLeaf).frame(width: 6, height: 16).accessibilityHidden(true)
                .alignmentGuide(.firstTextBaseline) {
                    ($0.height + UIFont.preferredFont(forTextStyle: .subheadline).capHeight) / 2
                }
            Text(title)
                .font(Type.secondStrong)
                .foregroundStyle(.inkSecond)
                .fixedSize(horizontal: false, vertical: true)
        }
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder
    private func words(_ whole: Whole) -> some View {
        VStack(alignment: .leading, spacing: Space.xxs) {
            Text(whole.title)
                .font(Type.name)
                .foregroundStyle(.ink)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityAddTraits(.isHeader)
            if !whole.folder.isEmpty {
                Text(whole.folder)
                    .font(Type.monoSmall)
                    .foregroundStyle(.inkThird)
                    .fixedSize(horizontal: false, vertical: true)
            }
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
            .foregroundStyle(.amberText)
            .padding(.horizontal, Space.s)
            .padding(.vertical, 6)
            .background(Color.fillStrong, in: Capsule())
            .padding(.bottom, Space.xs)
            .allowsHitTesting(false)
    }
}
