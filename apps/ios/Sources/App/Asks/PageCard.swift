// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A page of a program that somebody opened to read, such as "Usage": its words from the top, the keys
// that show more of it, and "Close". It waits for nothing, so it doesn't look like a question.

import SwiftUI

struct PageCard: View {
    let open: OpenAsk
    let page: Page
    let openTerminal: () -> Void

    @Environment(AppModel.self) private var model
    @Environment(\.verticalSizeClass) private var height
    @Environment(\.dynamicTypeSize) private var type
    /// Stays where somebody has scrolled to while only the numbers on it change.
    @State private var position = ScrollPosition()
    @State private var sending: String?
    /// When the last key went out: what comes right after it is read from its top.
    @State private var pressed: ContinuousClock.Instant?
    @State private var failure: String?

    private static let small = [
        (key: "left", pair: "right", symbol: "chevron.left", spoken: "Previous tab"),
        (key: "right", pair: "left", symbol: "chevron.right", spoken: "Next tab"),
        (key: "pageup", pair: "pagedown", symbol: "chevron.up", spoken: "Page up"),
        (key: "pagedown", pair: "pageup", symbol: "chevron.down", spoken: "Page down"),
    ]

    var body: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            // On its side the phone has no room for three lines around the rows.
            if height == .compact {
                HStack(spacing: Space.s) {
                    name
                    Spacer(minLength: 0)
                    buttons.fixedSize()
                    terminal
                }
                rows
            } else {
                name
                rows
                buttons
                terminal
            }
        }
        .padding(Space.s)
        .onChange(of: page.seen) { _, _ in
            // What was said about the picture before is over.
            failure = nil
            if let pressed, pressed.duration(to: .now) < .seconds(5) { position.scrollTo(y: 0) }
            pressed = nil
        }
        // Somebody may have gone to another one at the computer.
        .onChange(of: page.name) { _, _ in position.scrollTo(y: 0) }
        .accessibilityElement(children: .contain)
        .accessibilityAction(.escape) { press("esc") }
        .accessibilityIdentifier("page-card")
    }

    private var name: some View {
        Text(page.name)
            .font(Type.name)
            .foregroundStyle(.ink)
            .barSize()
            .accessibilityAddTraits(.isHeader)
            .accessibilityIdentifier("page-name")
    }

    @ViewBuilder private var rows: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(page.rows.enumerated()), id: \.offset) { row($1) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .textSelection(.enabled)
        }
        .scrollPosition($position)
        .scrollBounceBehavior(.basedOnSize)
        .fadingEdges()
        .scrollIndicatorsFlash(onAppear: true)
        if let failure {
            Label(failure, systemImage: "exclamationmark.triangle")
                .font(Type.noteStrong)
                .foregroundStyle(.danger)
                .accessibilityIdentifier("answer-failed")
        }
    }

    private var terminal: some View {
        Button("Open Terminal", action: openTerminal)
            .buttonStyle(.plainLink)
            .barSize()
            .accessibilityIdentifier("ask-terminal")
    }

    private var buttons: some View {
        HStack(spacing: Space.xs) {
            // Both of a pair where there is one of them, so that none moves away under a finger.
            ForEach(Self.small.filter { page.keys.contains($0.key) || page.keys.contains($0.pair) }, id: \.key) { one in
                let works = page.keys.contains(one.key)
                Button { press(one.key) } label: {
                    ZStack {
                        if sending == one.key { ProgressView() } else { Image(systemName: one.symbol) }
                    }
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(.ink)
                    .frame(width: 44, height: 44)
                    .background(Color.fillStrong, in: Circle())
                    .contentShape(Circle())
                }
                .buttonStyle(PressStyle(scale: 0.92))
                .disabled(!works)
                .opacity(works ? 1 : 0.4)
                .accessibilityLabel(one.spoken)
                .accessibilityIdentifier("page-\(one.key)")
            }
            Button { press("esc") } label: {
                if sending == "esc" { ProgressView().tint(Color.onSage) } else { Text("Close") }
            }
            .buttonStyle(CapsuleStyle(kind: .primary, height: 46))
            .accessibilityLabel("Close")
            .accessibilityIdentifier("page-close")
        }
        .barSize()
        .allowsHitTesting(sending == nil)
    }

    /// A long one wraps under its own first letter, so that a list and a table keep their shape.
    private func row(_ row: String) -> some View {
        let words = Ansi.plain(row)
        let indent = words.prefix { $0 == " " }.count
        // At its full width a row fits on the phone. A longer one, or large letters, would get a narrow column.
        let most = type.isAccessibilitySize ? 2 : words.count > 40 ? 20 : 40
        // Spaces that don't break are as wide as any letter here, and an empty row has a height.
        let space = String(repeating: "\u{A0}", count: indent == words.count ? 1 : min(indent, most))
        return HStack(alignment: .firstTextBaseline, spacing: 0) {
            if !space.isEmpty { Text(space).accessibilityHidden(true) }
            Text(Links.linked(AttributedString(words.dropFirst(indent))))
                .fixedSize(horizontal: false, vertical: true)
        }
        .font(Type.monoNote)
        .codeSize()
        .foregroundStyle(.inkSecond)
    }

    private func press(_ key: String) {
        guard sending == nil else { return }
        sending = key
        pressed = .now
        failure = nil
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        Task {
            do {
                // The computer takes it although the numbers on the page may have changed since. One that is
                // lost when the app is left is no news, so nothing keeps track of it.
                try await model.core.answer(
                    machine: open.machine.id, ask: open.ask.id, answer: .key(key: key, seen: page.seen))
            } catch Trouble.Refused(.notNow, _) {
                // The page is on its way out, or has no use for that key any more. Its next picture shows it.
            } catch {
                let words = Trouble.words(error)
                failure = words
                AccessibilityNotification.Announcement(words).post()
            }
            sending = nil
        }
    }
}
