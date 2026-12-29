// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// "Start Claude Code" in one tap: in the folder used last on that computer, without a window there.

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
        Task {
            do {
                try await model.start(machine: machine, app: app.id, folder: folder, window: false)
                started()
            } catch {
                model.problem = Trouble.words(error)
            }
            starting = false
        }
    }
}
