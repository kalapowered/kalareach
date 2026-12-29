// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// An agent that turned up on a computer since this phone last looked is offered once.

import SwiftUI

struct NewAppOffer: View {
    let card: MachineCard
    let app: InstalledApp

    @Environment(AppModel.self) private var model
    @State private var starting = false

    var body: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            Text("\(app.name) is now on \(card.machine.name)")
                .font(Type.name)
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: Space.xs) {
                Button(action: start) {
                    HStack(spacing: Space.xs) {
                        if starting { ProgressView().tint(Color.onSage) }
                        Text(starting ? "Starting" : "Start \(app.name)")
                    }
                }
                .buttonStyle(CapsuleStyle(kind: .primary, height: 44))
                .disabled(starting)
                    .accessibilityIdentifier("start-new")
                Button("Not now", action: seen)
                    .buttonStyle(CapsuleStyle(kind: .plain, height: 44, wide: false))
                    .accessibilityIdentifier("dismiss-new")
            }
        }
        .padding(Space.m)
        .background(Color.surface, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Radius.card, style: .continuous).strokeBorder(Color.line, lineWidth: 0.66)
        }
        .padding(.horizontal, Space.s)
    }

    private func start() {
        let folder = UserDefaults.standard.string(forKey: "start.folder.\(card.machine.id)")
        starting = true
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        Task {
            do {
                try await model.start(machine: card.machine.id, app: app.id, folder: folder, window: false)
                seen()
            } catch {
                model.problem = Trouble.words(error)
                starting = false
            }
        }
    }

    private func seen() {
        model.core.appSeen(machine: card.machine.id, app: app.id)
    }
}
