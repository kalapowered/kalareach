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
            .onChange(of: model.owesOffer) { _, _ in next() }
            .onChange(of: model.accountShown) { _, _ in showAsks() }
            .onChange(of: model.sheetsUp) { _, _ in showAsks() }
            .onChange(of: model.typing) { _, typing in
                Task {
                    // A box or a list that the keyboard went for isn't up yet, and comes first.
                    if !typing { try? await Task.sleep(for: .milliseconds(600)) }
                    next()
                }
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
        .fullScreenCover(item: $model.pairing, onDismiss: next) { request in
            standing(request.id, PairView(request: request))
        }
        .sheet(item: $model.newSession, onDismiss: next) { request in
            standing(request.id, NewSessionSheet(request: request))
        }
        // Here, and not on the first screen: that screen goes when the first computer is added.
        .sheet(isPresented: $model.accountSheet, onDismiss: {
            model.accountShown = false
            next()
        }) {
            standing(model.accountPage, AccountSheet())
        }
        .sheet(item: $model.join, onDismiss: next) { request in
            standing(request.id, JoinSheet(request: request))
        }
        .task(id: "\(model.sheetAsked?.uuidString ?? "") \(phase == .active)") { await bringUp() }
    }

    private func next() {
        showAsks()
        model.offerIfNew()
    }

    private func standing(_ id: UUID, _ sheet: some View) -> some View {
        // One place for all its pages: the first page of a sheet that turns into another one goes, and
        // the sheet stands.
        ZStack { sheet }
            .environment(model)
            .tint(Color.sageText)
            .onAppear { model.sheetsUp.insert(id) }
            .onDisappear { model.sheetsUp.remove(id) }
    }

    /// SwiftUI drops a sheet without a word when it is asked for while another one is leaving. What
    /// asked for it stays set then, and holds back everything else, so it is asked for once more.
    private func bringUp() async {
        guard let asked = model.sheetAsked, phase == .active, (try? await Task.sleep(for: .seconds(1.5))) != nil,
              !model.sheetsUp.contains(asked) else { return }
        if model.pairing != nil {
            again(\.pairing)
        } else if model.newSession != nil {
            again(\.newSession)
        } else if model.accountSheet {
            model.accountSheet = false
            Task {
                try? await Task.sleep(for: .milliseconds(100))
                model.accountSheet = true
            }
        } else {
            again(\.join)
        }
    }

    private func again<Request>(_ sheet: ReferenceWritableKeyPath<AppModel, Request?>) {
        let request = model[keyPath: sheet]
        model[keyPath: sheet] = nil
        // Not in the task that this ends. SwiftUI has to see that it was gone.
        Task {
            try? await Task.sleep(for: .milliseconds(100))
            if model[keyPath: sheet] == nil { model[keyPath: sheet] = request }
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
                if old == .background { model.bringBackUnseen() }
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
                    model.offerIfNew()
                }
            }
    }

    /// What may rise, and whether a tapped one holds the rest back: when that is over, an offer comes too.
    private var waiting: [String] { [model.openedAsk ?? ""] + model.asksToShow.map(\.id) }

    private func showAsks() {
        needsYou.update(model: model, active: phase == .active)
    }
}
