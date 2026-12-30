// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Nothing paired yet. What this is, the line to run on the computer, and the two ways to pair.

import SwiftUI

struct WelcomeView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type
    @State private var windows = false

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
                    step(1, "Run this in \(windows ? "PowerShell" : "a terminal") on your computer") { InstallLine(windows: $windows) }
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
}
