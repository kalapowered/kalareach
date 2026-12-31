// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What can't be taken back waits until it stands still: it may have come up, or moved, under a finger
// that was on its way to something else. A touch that began elsewhere or too soon never counts.

import SwiftUI

extension View {
    /// Takes no touches until 400 ms after it has come to rest, on arrival and after any move.
    func settled() -> some View { modifier(Settled()) }
}

private struct Settled: ViewModifier {
    /// The card and the sheet take about half a second to arrive.
    @State private var arrived = false
    @State private var still = true
    @State private var frame = CGRect.null

    func body(content: Content) -> some View {
        content
            // A cover, and not `allowsHitTesting(false)`: that takes the keyboard from a field inside for as long,
            // and the card moves with every line that somebody writes in one.
            .overlay {
                if !arrived || !still {
                    Color.clear.contentShape(Rectangle()).onTapGesture {}.accessibilityHidden(true)
                }
            }
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global).integral } action: { frame = $0 }
            .task {
                try? await Task.sleep(for: .milliseconds(900))
                arrived = true
            }
            .task(id: frame) {
                still = false
                // Cancelled by the next move.
                do { try await Task.sleep(for: .milliseconds(400)) } catch { return }
                still = true
            }
    }
}
