// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// In the dark the system's lists have neutral grey rows, and every other card of the app is blue.

import SwiftUI

extension View {
    /// Gives the rows of an inset list the colour of a card. In light the system's are white already.
    func cardRows() -> some View { modifier(CardRows()) }
}

private struct CardRows: ViewModifier {
    @Environment(\.colorScheme) private var look

    func body(content: Content) -> some View {
        content.listRowBackground(look == .dark ? RowGround() : nil)
    }
}

/// The system marks a row under a finger only on the ground that it drew itself.
private struct RowGround: View {
    @State private var pressed = false

    var body: some View {
        Color.surface.overlay(pressed ? Color.fillStrong : .clear).background(Touched(pressed: $pressed))
    }
}

/// Tells whether the list's cell around it is under a finger, or leads to the page that is coming in.
private struct Touched: UIViewRepresentable {
    @Binding var pressed: Bool

    func makeUIView(context: Context) -> Watcher { Watcher { pressed = $0 } }
    func updateUIView(_ view: Watcher, context: Context) {}

    final class Watcher: UIView {
        private let tell: (Bool) -> Void
        private var watches: [NSKeyValueObservation] = []

        init(tell: @escaping (Bool) -> Void) {
            self.tell = tell
            super.init(frame: .zero)
            isUserInteractionEnabled = false
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            var above = superview
            while let view = above, !(view is UICollectionViewCell) { above = view.superview }
            guard window != nil, let cell = above as? UICollectionViewCell else { return watches = [] }
            watches = [\UICollectionViewCell.isHighlighted, \.isSelected].map { state in
                cell.observe(state) { [weak self] cell, _ in
                    MainActor.assumeIsolated { self?.tell(cell.isHighlighted || cell.isSelected) }
                }
            }
        }
    }
}
