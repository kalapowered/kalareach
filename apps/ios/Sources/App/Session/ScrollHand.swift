// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What a finger does with a scroll view, as UIKit knows it. SwiftUI's scroll phase says it after the
// fact, and by then words that arrive may have moved the page back under the finger.

import SwiftUI

@MainActor
final class ScrollHand {
    fileprivate weak var scroll: UIScrollView?
    /// A finger is on the conversation.
    var down: Bool { scroll?.isTracking ?? false }
    /// A finger is on the conversation, or it still glides from one.
    var scrolling: Bool { scroll.map { $0.isTracking || $0.isDecelerating } ?? false }
}

/// Stands in the content of a scroll view and listens to the pan that moves it.
struct ScrollHandProbe: UIViewRepresentable {
    let hand: ScrollHand
    /// A finger moves the page up.
    let up: () -> Void
    /// The finger is off, with this much under the screen.
    let lifted: (CGFloat) -> Void

    func makeUIView(context: Context) -> Probe { Probe(hand) }

    func updateUIView(_ view: Probe, context: Context) {
        view.up = up
        view.lifted = lifted
    }

    final class Probe: UIView {
        private let hand: ScrollHand
        /// The scroll view that this one listens to.
        private weak var mine: UIScrollView?
        var up: () -> Void = {}
        var lifted: (CGFloat) -> Void = { _ in }

        init(_ hand: ScrollHand) {
            self.hand = hand
            super.init(frame: .zero)
            isUserInteractionEnabled = false
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            mine?.panGestureRecognizer.removeTarget(self, action: #selector(panned))
            // A list made anew can arrive before the old one leaves, and the hand is then on the new one.
            if hand.scroll === mine { hand.scroll = nil }
            mine = nil
            guard window != nil else { return }
            // The scroll view that carries the content is the nearest one above.
            var above = superview
            while let view = above, !(view is UIScrollView) { above = view.superview }
            guard let scroll = above as? UIScrollView else {
                return assertionFailure("no scroll view above the conversation")
            }
            mine = scroll
            hand.scroll = scroll
            scroll.panGestureRecognizer.addTarget(self, action: #selector(panned))
        }

        @objc private func panned(_ pan: UIPanGestureRecognizer) {
            guard let scroll = hand.scroll else { return }
            switch pan.state {
            case .began, .changed:
                // Down the screen is up the conversation. Coming back from a pull past the end is no
                // scroll up while nothing is under the screen.
                if pan.velocity(in: scroll).y > 0, scroll.below > 0 { up() }
            case .ended, .cancelled:
                // Let go while the finger moves down the screen, from the end or above it, is a flick
                // up: the page glides on, and may not have left the end yet.
                if pan.velocity(in: scroll).y > 0, scroll.below > -1 { up() } else { lifted(scroll.below) }
            default:
                break
            }
        }
    }
}

private extension UIScrollView {
    /// How much is under the screen.
    var below: CGFloat { contentSize.height + adjustedContentInset.bottom - contentOffset.y - bounds.height }
}
