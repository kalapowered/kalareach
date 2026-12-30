// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The four arrows of the terminal's key row and of a full-screen program.

import SwiftUI

/// The four arrows as one cluster. A tap sends one, holding one repeats it, and a drag that starts
/// after a short hold moves the cursor step by step. A finger on its way to a scroll does none of it.
struct Arrows: View {
    let press: (TerminalController.Arrow) -> Void
    /// Set while a finger holds an arrow: a row that scrolls stays put then.
    @Binding var held: Bool
    /// The same word that greys the arrows, asked before every key: what is sent while the computer
    /// can't be reached is kept by the core and arrives all at once.
    let reachable: () -> Bool
    /// Across the whole width, each as wide as the next.
    var wide = false

    @State private var holds = 0
    /// The arrow that the latest finger is on.
    @State private var holding: TerminalController.Arrow?
    @State private var repeating: Task<Void, Never>?
    @State private var sent = false
    @State private var dragged: CGSize?
    @State private var released = Date.distantPast

    var body: some View {
        HStack(spacing: wide ? 6 : 2) {
            arrow(.left, "arrow.left", "Left")
            arrow(.up, "arrow.up", "Up")
            arrow(.down, "arrow.down", "Down")
            arrow(.right, "arrow.right", "Right")
        }
        .sensoryFeedback(.impact(weight: .light), trigger: holds)
        // A hold that the row's own end interrupts never ends by itself.
        .onDisappear { repeating?.cancel() }
    }

    private func arrow(_ direction: TerminalController.Arrow, _ symbol: String, _ name: String) -> some View {
        Button {
            // The end of a hold is not a tap as well.
            if !held, Date.now.timeIntervalSince(released) > 0.2 { press(direction) }
        } label: {
            Image(systemName: symbol)
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.ink)
                .frame(minWidth: 38, maxWidth: wide ? .infinity : 38, minHeight: 36, maxHeight: 36)
                .background(Color.fill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .frame(minWidth: 40, minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .gesture(Hold(
            began: { _ in begin(direction) },
            moved: { move(direction, $1) },
            ended: { end(direction, lifted: $0) }))
        .accessibilityLabel(name)
        .accessibilityIdentifier("arrow-\(name.lowercased())")
    }

    private func begin(_ direction: TerminalController.Arrow) {
        guard reachable() else { return }
        held = true
        holding = direction
        holds += 1
        sent = false
        dragged = nil
        // A second finger takes over, so the first one's repeats stop.
        repeating?.cancel()
        repeating = Task {
            try? await Task.sleep(for: .milliseconds(150))
            while !Task.isCancelled, reachable() {
                press(direction)
                sent = true
                try? await Task.sleep(for: .milliseconds(80))
            }
        }
    }

    /// One step for every 14 points across and every 28 up or down.
    private func move(_ direction: TerminalController.Arrow, _ by: CGSize) {
        guard holding == direction, reachable() else { return }
        if dragged == nil {
            guard hypot(by.width, by.height) > 6 else { return }
            repeating?.cancel()
            dragged = .zero
        }
        guard var done = dragged else { return }
        while abs(by.width - done.width) >= 14 {
            let right = by.width > done.width
            press(right ? .right : .left)
            done.width += right ? 14 : -14
        }
        while abs(by.height - done.height) >= 28 {
            let down = by.height > done.height
            press(down ? .down : .up)
            done.height += down ? 28 : -28
        }
        dragged = done
    }

    private func end(_ direction: TerminalController.Arrow, lifted: Bool) {
        // A finger that another one took over from has nothing more to say.
        guard holding == direction else { return }
        repeating?.cancel()
        // Lifted before anything repeated: that was a slow tap.
        if lifted, !sent, dragged == nil, reachable() { press(direction) }
        released = .now
        held = false
    }
}
