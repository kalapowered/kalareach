// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One line that says why something didn't work, and goes away by itself. It sits above the bar at
// the bottom, never over a title or a switch.

import SwiftUI

struct ProblemLine: View {
    @Environment(AppModel.self) private var model
    @Environment(\.accessibilityReduceMotion) private var reduce

    var body: some View {
        ZStack {
            // A failure comes first. A computer that keeps a tap waiting is said until that is over.
            if let message = model.problem ?? model.slow.last.map({ "\($0) hasn't answered yet." }) {
                Text(message)
                    .font(Type.noteStrong)
                    .foregroundStyle(.ink)
                    .multilineTextAlignment(.leading)
                    .padding(.horizontal, Space.m)
                    .padding(.vertical, Space.s)
                    .glassEffect(.regular, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
                    .padding(.horizontal, Space.m)
                    .transition(reduce ? .opacity : .move(edge: .bottom).combined(with: .opacity))
                    .onTapGesture {
                        if model.problem != nil { model.problem = nil } else { model.slow = [] }
                    }
                    .accessibilityIdentifier("problem")
                    .task(id: message) {
                        AccessibilityNotification.Announcement(message).post()
                        guard model.problem != nil else { return }
                        try? await Task.sleep(for: .seconds(4))
                        if !Task.isCancelled { model.problem = nil }
                    }
            }
        }
        .animation(Motion.either(Motion.quick, reduce: reduce), value: model.problem)
    }
}
