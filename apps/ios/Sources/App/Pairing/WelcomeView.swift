// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Nothing paired yet. What this is, the line to run on the computer, and the two ways to pair.

import SwiftUI

struct WelcomeView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type
    @State private var windows = false
    /// Some computers, Ubuntu among them, come without curl.
    @State private var wget = false
    @State private var copied = false

    private var line: String {
        windows ? Brand.installWindows : wget ? Brand.installUnixWget : Brand.installUnix
    }

    /// Broken before the address and nowhere else, so that the pipe stays with its command.
    private var shown: String {
        guard let address = line.range(of: " https://") else { return line }
        return line[..<address.lowerBound] + "\n" + line[line.index(after: address.lowerBound)...]
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 0) {
                // A quarter of the screen at most, so both steps and both buttons are in view, and less on a
                // phone of 5.8 inches, where the steps below need the room.
                DoorScene()
                    .frame(maxWidth: 402)
                    .containerRelativeFrame(.vertical) { height, _ in
                        min(244, height * 0.25, max(96, height - 456))
                    }
                Text("\(Text(Brand.wordStart).foregroundStyle(Color.ink))\(Text(Brand.wordEnd).foregroundStyle(Color.sage))")
                    .font(.custom(Brand.wordmarkFont, size: 36, relativeTo: .largeTitle))
                    .accessibilityLabel(Brand.name)
                    .accessibilityAddTraits(.isHeader)
                Text("Remote control for your terminals")
                    .font(Type.body)
                    .foregroundStyle(.inkSecond)
                    .multilineTextAlignment(.center)
                    .padding(.top, 6)
                    .padding(.horizontal, Space.page)

                VStack(alignment: .leading, spacing: Space.l) {
                    // The Windows line only works in PowerShell.
                    step(1, "Run this in \(windows ? "PowerShell" : "a terminal") on your computer") { install }
                    step(2, "Scan the code it shows") {
                        Text("Or type its 8 characters.").font(Type.second).foregroundStyle(.inkSecond)
                    }
                }
                .padding(.horizontal, Space.page)
                .padding(.top, Space.xl)
                .padding(.bottom, Space.m)

                // With very large text the buttons would cover the steps, so they follow them.
                if type.isAccessibilitySize { ways }
            }
            .frame(maxWidth: 560)
            .frame(maxWidth: .infinity)
        }
        .scrollBounceBehavior(.basedOnSize)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if !type.isAccessibilitySize { ways.background(Color.ground.ignoresSafeArea()) }
        }
    }

    private var ways: some View {
        VStack(spacing: 0) {
            Button {
                model.pairing = PairingRequest(start: .camera)
            } label: {
                Label("Scan the code", systemImage: "viewfinder")
            }
            .buttonStyle(.primary)
            .accessibilityIdentifier("scan")
            Button("Type the code") { model.pairing = PairingRequest(start: .typing) }
                .buttonStyle(.plainLink)
                .accessibilityIdentifier("type-code")
            // The code comes first; an account is for those who want one.
            Button(model.account.email.map { "Signed in as \($0)" } ?? "Sign in") {
                model.accountShown = true
                model.accountSheet = true
            }
            .font(Type.note)
            .foregroundStyle(.inkSecond)
            .frame(minHeight: 44)
            .accessibilityIdentifier("open-account")
        }
        .frame(maxWidth: 520)
        .padding(.horizontal, Space.page)
        .padding(.top, Space.xs)
        .padding(.bottom, Space.xxs)
        .frame(maxWidth: .infinity)
    }

    private func step(_ number: Int, _ title: String, @ViewBuilder content: () -> some View) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 14) {
            Text("\(number)")
                .font(.title2.weight(.light))
                .foregroundStyle(.sageText)
                .monospacedDigit()
                .frame(minWidth: 14)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: Space.xxs) {
                Text(title).font(Type.name)
                content()
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var install: some View {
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
                .lineLimit(2)
                .minimumScaleFactor(0.5)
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
