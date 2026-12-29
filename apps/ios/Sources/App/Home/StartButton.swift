// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// "Start Claude Code" in one tap: in the folder used last on that computer, and with a window there
// if that was chosen last.

import SwiftUI

struct StartButton: View {
    let machine: String
    let app: InstalledApp
    var started: () -> Void = {}

    @Environment(AppModel.self) private var model
    @State private var starting = false

    var body: some View {
        Button(action: start) {
            HStack(spacing: Space.xs) {
                if starting { ProgressView().tint(Color.onSage) }
                Text(starting ? "Starting" : "Start \(app.name)")
            }
        }
        .disabled(starting)
    }

    private func start() {
        starting = true
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        let folder = UserDefaults.standard.string(forKey: "start.folder.\(machine)")
        // The switch in New session, where this computer has a screen to open on.
        let window = UserDefaults.standard.bool(forKey: "start.window")
            && model.card(machine)?.machine.canShowWindows == true
        Task {
            do {
                try await model.start(machine: machine, app: app.id, folder: folder, window: window)
                started()
            } catch {
                model.problem = Trouble.words(error)
            }
            starting = false
        }
    }
}
