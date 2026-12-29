// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A dialog that only the program's screen shows: its rows as they stand, and a button for each key it
// takes. The card stays until the screen is back to normal.

import SwiftUI

struct DialogAnswer: View {
    let rows: [String]
    let keys: [String]
    /// Which picture of the screen `rows` is.
    let seen: UInt64
    var openTerminal: (() -> Void)? = nil
    /// Presses one key on the computer. It fails when the screen is no longer the one shown here.
    let press: (String) async throws -> Void

    @State private var height: CGFloat = 0
    @State private var sending: String?
    @State private var failure: String?
    /// Off for a moment after the screen shows something else: a key is for what was read.
    @State private var still = true

    var body: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            if !rows.isEmpty { screen }
            // In the same order whatever the computer names first, so that a key is where it was.
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 48), spacing: Space.xs)], spacing: Space.xs) {
                ForEach(keys.sorted { Self.place($0) < Self.place($1) }, id: \.self) { key($0) }
            }
            .allowsHitTesting(still)
            if let failure {
                Label(failure, systemImage: "exclamationmark.triangle")
                    .font(Type.noteStrong)
                    .foregroundStyle(.danger)
                    .accessibilityIdentifier("answer-failed")
            }
            if let openTerminal {
                Button("Open Terminal", action: openTerminal)
                    .buttonStyle(.plainLink)
                    .accessibilityIdentifier("ask-terminal")
            }
        }
        // What was said about the screen before is over once it shows something else.
        .onChange(of: seen) { _, _ in failure = nil }
        .task(id: seen) {
            still = false
            do { try await Task.sleep(for: .milliseconds(400)) } catch { return }
            still = true
        }
    }

    /// The rows line up as they do on the screen, so a long one scrolls sideways and doesn't wrap.
    private var screen: some View {
        ScrollView([.horizontal, .vertical]) {
            Text(Ansi.attributed(rows.joined(separator: "\n")))
                .font(Type.monoNote)
                .foregroundStyle(Color.blockText)
                .fixedSize()
                .padding(Space.s)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
        }
        // What is asked stands at the end.
        .defaultScrollAnchor(.bottomLeading)
        .scrollBounceBehavior(.basedOnSize, axes: [.horizontal, .vertical])
        .frame(height: min(height == 0 ? 80 : height, 200))
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.block, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
        .accessibilityIdentifier("ask-rows")
    }

    private func key(_ name: String) -> some View {
        let (label, spoken) = Self.words(name)
        let enter = name == "enter"
        return Button {
            send(name)
        } label: {
            Group {
                if sending == name {
                    ProgressView().tint(enter ? Color.onSage : Color.ink)
                } else {
                    Text(label).lineLimit(1).minimumScaleFactor(0.6)
                }
            }
            .font(Type.button)
            .foregroundStyle(enter ? Color.onSage : Color.ink)
            .padding(.horizontal, Space.xxs)
            .frame(maxWidth: .infinity, minHeight: 48)
            .background(enter ? Color.sageFill : Color.fillStrong, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(PressStyle(scale: 0.94))
        // One key at a time: the next is for the screen that this one leaves behind.
        .disabled(sending != nil && sending != name)
        .opacity(sending != nil && sending != name ? 0.4 : 1)
        .allowsHitTesting(sending == nil)
        .accessibilityLabel(spoken)
        .accessibilityIdentifier("key-\(name)")
    }

    /// Digits, then y and n, the arrows, and the keys that answer last.
    private static func place(_ key: String) -> Int {
        let order = ["y", "n", "up", "down", "left", "right", "tab", "space", "esc", "enter"]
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
