// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The line that installs kr on a computer, to type there or to send there.

import SwiftUI

struct InstallLine: View {
    @Binding var windows: Bool
    /// Some computers, Ubuntu among them, come without curl.
    @State private var wget = false
    @State private var copied = false
    @Environment(\.dynamicTypeSize) private var type

    private var line: String {
        windows ? Brand.installWindows : wget ? Brand.installUnixWget : Brand.installUnix
    }

    /// Broken before the address and nowhere else, so that the pipe stays with its command. With very
    /// large text the address is broken too, after its name.
    private var shown: String {
        let rows = line.replacing(" https://", with: "\nhttps://", maxReplacements: 1)
        return type.isAccessibilitySize ? rows.replacing("/install", with: "\n/install", maxReplacements: 1) : rows
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            // One above the other when the words are too large to sit side by side.
            ViewThatFits(in: .horizontal) {
                HStack(spacing: Space.l) { systems }
                VStack(alignment: .leading, spacing: 0) { systems }
            }
            .padding(.top, Space.xs)

            Text(shown)
                .font(Type.monoNote)
                .foregroundStyle(Color.blockText)
                .lineLimit(type.isAccessibilitySize ? 3 : 2)
                .minimumScaleFactor(0.5)
                .barSize()
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, Space.m)
                .padding(.vertical, 14)
                .background(Color.block, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
                .accessibilityLabel(line)
                .accessibilityIdentifier("install-line")

            ViewThatFits(in: .horizontal) {
                HStack(spacing: Space.l) { carry }
                VStack(alignment: .leading, spacing: 0) { carry }
            }
            // Larger, "computer" breaks in two on a small phone.
            .dynamicTypeSize(...DynamicTypeSize.accessibility3)

            // Side by side, or one above the other when they don't fit.
            ViewThatFits(in: .horizontal) {
                HStack(spacing: Space.s) { small }
                VStack(alignment: .leading, spacing: 0) { small }
            }
        }
    }

    @ViewBuilder
    private var small: some View {
        Text("Type it as one line.").font(Type.note).foregroundStyle(.inkThird)
        if !windows {
            Button(wget ? "Use curl instead" : "No curl? Use wget") { wget.toggle() }
                .font(Type.note)
                .foregroundStyle(.sageText)
                .buttonStyle(PressStyle())
                .frame(minHeight: 44)
                .accessibilityIdentifier("no-curl")
        }
    }

    @ViewBuilder
    private var carry: some View {
        ShareLink(item: line) {
            Label("Send to computer", systemImage: "square.and.arrow.up").frame(minHeight: 44)
        }
        .font(Type.secondStrong)
        .foregroundStyle(.sageText)
        .buttonStyle(PressStyle())

        Button {
            UIPasteboard.general.string = line
            copied = true
        } label: {
            Label(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc")
                .frame(minHeight: 44)
                .contentTransition(.symbolEffect(.replace))
        }
        .font(Type.secondStrong)
        .foregroundStyle(.sageText)
        .buttonStyle(PressStyle())
        .sensoryFeedback(.success, trigger: copied) { _, now in now }
        .task(id: copied) {
            guard copied else { return }
            try? await Task.sleep(for: .seconds(1.6))
            copied = false
        }
    }

    @ViewBuilder
    private var systems: some View {
        system("macOS or Linux", on: !windows) { windows = false }
        system("Windows", on: windows) { windows = true }
    }

    private func system(_ title: String, on: Bool, pick: @escaping () -> Void) -> some View {
        Button(action: pick) {
            Text(title)
                .font(Type.noteStrong)
                .foregroundStyle(on ? Color.ink : Color.inkThird)
                .padding(.bottom, 4)
                .overlay(alignment: .bottom) {
                    Capsule().fill(on ? Color.sage : .clear).frame(height: 2)
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle())
        .accessibilityAddTraits(on ? [.isSelected] : [])
    }
}
