// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

struct RootView: View {
    @Bindable var model: AppModel
    @Environment(\.scenePhase) private var phase
    @Environment(\.colorScheme) private var scheme
    @State private var needsYou = NeedsYouPresenter()

    // Three pieces, because the compiler gives up on one chain of them all on an Intel Mac.
    var body: some View {
        followed
            .onChange(of: model.join) { _, _ in showAsks() }
            .onChange(of: model.joinUp) { _, _ in showAsks() }
            .onChange(of: model.comparing) { _, _ in showAsks() }
            .onChange(of: model.justPaired) { _, _ in
                showAsks()
                model.offerIfNew()
            }
            .onChange(of: model.offerNotifications) { _, _ in showAsks() }
            .onChange(of: model.typing) { _, _ in
                showAsks()
                model.offerIfNew()
            }
            .onChange(of: model.onScreen) { _, shown in
                // Not at a start that nobody sees, which brings the session back to the screen: its
                // notifications are still news.
                if let shown, phase == .active { PushHooks.seen(shown) }
                showAsks()
            }
            .onChange(of: model.inTerminal) { _, _ in showAsks() }
    }

    private var screens: some View {
        ZStack {
            Color.ground.ignoresSafeArea()
            if model.hasMachines {
                HomeView()
            } else {
                WelcomeView()
            }
        }
        .environment(model)
        // The next sheet can only come up once this one has gone.
        .fullScreenCover(item: $model.pairing, onDismiss: {
            Task { await model.offerNotificationsIfNeverAsked() }
        }) { request in
            PairView(request: request).environment(model).tint(Color.sageText)
        }
        .sheet(item: $model.newSession, onDismiss: model.offerIfNew) { request in
            NewSessionSheet(request: request).environment(model).tint(Color.sageText)
        }
        .sheet(isPresented: $model.offerNotifications, onDismiss: model.offerIfNew) {
            NotificationsOffer().tint(Color.sageText)
        }
        // Here, and not on the first screen: that screen goes when the first computer is added.
        .sheet(isPresented: $model.accountSheet, onDismiss: {
            model.accountShown = false
            model.accountClosed()
        }) {
            AccountSheet().environment(model).tint(Color.sageText)
        }
        .sheet(item: $model.join, onDismiss: model.offerIfNew) { request in
            JoinSheet(request: request).environment(model).tint(Color.sageText)
        }
    }

    private var followed: some View {
        screens
            .onOpenURL { model.open(url: $0) }
            // A program that asks a session for its colours is told what the person looks at.
            .onChange(of: scheme, initial: true) { _, scheme in
                model.core.appearance(dark: scheme == .dark)
            }
            .onChange(of: waiting, initial: true) { _, _ in
                showAsks()
                model.offerIfNew()
            }
            .onChange(of: phase) { old, phase in
                // Opening the app brings up what waits, like a bank asking to confirm a payment.
                if old == .background { model.bringBackAll() }
                if phase == .active {
                    // The system turns the scheme over and back while it pictures the app for its switcher.
                    model.core.appearance(dark: scheme == .dark)
                    showAsks()
                    // What arrived while the app was away is about a session that is now in front again.
                    if let shown = model.onScreen { PushHooks.seen(shown) }
                }
            }
            .onChange(of: model.covers.isEmpty) { _, free in
                // What covered the screen is still leaving, and nothing can be presented yet.
                guard free else { return }
                Task {
                    try? await Task.sleep(for: .milliseconds(600))
                    showAsks()
                }
            }
            .onChange(of: model.pairing) { _, _ in
                showAsks()
                model.offerIfNew()
            }
    }

    private var waiting: [String] { model.asksToShow.map(\.id) }

    private func showAsks() {
        needsYou.update(model: model, active: phase == .active)
    }
}
