// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

@main
struct KalaReachApp: App {
    @UIApplicationDelegateAdaptor private var delegate: AppDelegate
    @Environment(\.scenePhase) private var phase
    /// The app was in the background.
    @State private var away = false

    var body: some Scene {
        WindowGroup {
            Group {
                switch delegate.launch {
                case .ready(let model):
                    RootView(model: model)
                        .modifier(TellAppearance(core: model.core))
                case .failed(let why):
                    CouldNotStart(why: why) {
                        delegate.start()
                        // The app is already in front, so no change of phase will tell the core.
                        wake(true)
                    }
                }
            }
            .tint(Color.sageText)
        }
        .onChange(of: phase, initial: true) { old, phase in
            if case .ready(let model) = delegate.launch {
                if old == .active { model.leaves() }
                if phase == .background { away = true }
                if phase == .active, away {
                    away = false
                    model.comesBack()
                }
            }
            if phase != .inactive {
                wake(phase == .active)
            } else if old == .active, case .ready(let model) = delegate.launch {
                // The app switcher, from where it can be swiped away.
                model.keep()
            }
        }
    }

    private func wake(_ active: Bool) {
        // iOS may start the app before the phone is first unlocked, when the keychain doesn't answer.
        if active, case .failed = delegate.launch { delegate.start() }
        guard case .ready(let model) = delegate.launch else { return }
        guard active else {
            model.keep()
            return Notifications.leave(model: model)
        }
        Kept.discard()
        model.core.active(active: true)
        Task { await Notifications.opened() }
        Task { await Notifications.refresh(core: model.core) }
    }
}

/// A program on a computer may ask for the terminal's colours: the core tells it what the phone draws.
private struct TellAppearance: ViewModifier {
    let core: any CoreProtocol
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        content.onChange(of: scheme, initial: true) { _, scheme in core.appearance(dark: scheme == .dark) }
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
