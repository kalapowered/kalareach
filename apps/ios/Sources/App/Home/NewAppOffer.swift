// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// An agent that turned up on a computer since this phone last looked is offered once.

import SwiftUI

struct NewAppOffer: View {
    let card: MachineCard
    let app: InstalledApp

    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type

    var body: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            Text("\(app.name) is now on \(card.machine.name)")
                .font(Type.name)
                .fixedSize(horizontal: false, vertical: true)
            let layout = type.isAccessibilitySize
                ? AnyLayout(VStackLayout(spacing: Space.xxs)) : AnyLayout(HStackLayout(spacing: Space.xs))
            layout {
                StartButton(machine: card.machine.id, app: app, started: seen)
                    .buttonStyle(CapsuleStyle(kind: .primary, height: 44))
                    .accessibilityIdentifier("start-new")
                Button("Not now", action: seen)
                    .buttonStyle(CapsuleStyle(kind: .plain, height: 44, wide: type.isAccessibilitySize))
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

    private func seen() {
        model.core.appSeen(machine: card.machine.id, app: app.id)
    }
}
