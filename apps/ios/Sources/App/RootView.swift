// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

struct RootView: View {
    @Bindable var model: AppModel
    @Environment(\.scenePhase) private var phase
    @State private var needsYou = NeedsYouPresenter()

    var body: some View {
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
        .sheet(item: $model.newSession) { request in
            NewSessionSheet(request: request).environment(model).tint(Color.sageText)
        }
        .sheet(isPresented: $model.offerNotifications) {
            NotificationsOffer().tint(Color.sageText)
        }
        .onOpenURL { model.open(url: $0) }
        .onChange(of: waiting, initial: true) { _, _ in showAsks() }
        .onChange(of: phase) { old, phase in
            // Opening the app brings up what waits, like a bank asking to confirm a payment.
            if old == .background { model.bringBackAll() }
            if phase == .active { showAsks() }
        }
        .onChange(of: model.pairing) { _, _ in showAsks() }
        .onChange(of: model.justPaired) { _, _ in showAsks() }
        .onChange(of: model.offerNotifications) { _, _ in showAsks() }
        .onChange(of: model.typing) { _, _ in showAsks() }
        .onChange(of: model.onScreen) { _, _ in showAsks() }
        .onChange(of: model.inTerminal) { _, _ in showAsks() }
    }

    private var waiting: [String] { model.asksToShow.map(\.id) }

    private func showAsks() {
        needsYou.update(model: model, active: phase == .active)
    }
}
