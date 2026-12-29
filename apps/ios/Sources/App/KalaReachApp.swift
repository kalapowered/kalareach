// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

@main
struct KalaReachApp: App {
    @UIApplicationDelegateAdaptor private var delegate: AppDelegate
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            Group {
                switch delegate.launch {
                case .ready(let model):
                    RootView(model: model)
                case .failed(let why):
                    CouldNotStart(why: why) { delegate.start() }
                }
            }
            .tint(Color.sageText)
        }
        .onChange(of: phase, initial: true) { _, phase in
            guard case .ready(let model) = delegate.launch, phase != .inactive else { return }
            model.core.active(active: phase == .active)
            if phase == .active { Task { await Notifications.refresh(core: model.core) } }
        }
    }
}

/// The core keeps its state on this phone. If it can't be read, say so and let the person try again.
private struct CouldNotStart: View {
    let why: String
    let again: () -> Void

    var body: some View {
        VStack(spacing: Space.m) {
            DoorMark().frame(width: 56, height: 62)
            Text("KalaReach couldn't start").font(Type.machineName)
            Text(why).font(Type.second).foregroundStyle(.inkSecond).multilineTextAlignment(.center)
            Button("Try again", action: again).buttonStyle(CapsuleStyle(kind: .primary, wide: false))
        }
        .padding(Space.xl)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.ground)
    }
}
