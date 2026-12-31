// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What a finger does with a scroll view, as UIKit knows it. SwiftUI's scroll phase says it after the
// fact, and by then words that arrive may have moved the page back under the finger.

import SwiftUI

@MainActor
final class ScrollHand {
    fileprivate weak var scroll: UIScrollView?
    fileprivate weak var probe: ScrollHandProbe.Probe?
    /// A finger is on the conversation.
    var down: Bool { scroll?.isTracking ?? false }
    /// A finger is on the conversation, or it still glides from one.
    var scrolling: Bool { scroll.map { $0.isTracking || $0.isDecelerating } ?? false }
    /// How long the page is, as SwiftUI has it. UIKit still has the old length when a row has just opened.
    var length: CGFloat = 0

    /// Where the line about what is new stands on the page.
    var line: CGFloat = 0

    /// When the room for the page last changed.
    var resized = ContinuousClock.now

    /// A row is about to open. Said before it grows: what follows the end would take it from under the finger.
    func opens() { probe?.up() }

    /// The page became this much longer above what is read. Said to the property: a glide goes on.
    func goesOn(by more: CGFloat) {
        guard let scroll else { return }
        scroll.contentOffset.y = max(scroll.contentOffset.y + more, -scroll.adjustedContentInset.top)
    }

    /// To the end after the page became shorter: SwiftUI would go to where the end was, and show nothing there.
    func toEnd() {
        guard let scroll else { return }
        let insets = scroll.adjustedContentInset
        let end = max(length + insets.bottom - scroll.bounds.height, -insets.top)
        scroll.setContentOffset(CGPoint(x: scroll.contentOffset.x, y: end), animated: false)
    }

    /// The row is open and has this place in the conversation. It stays where it was tapped, and the page goes up
    /// only as far as its end needs, or until its top is at the top. The last row takes along the little that
    /// can stand under it, so that the page follows the end again.
    fileprivate func opened(_ row: CGRect) {
        // SwiftUI has told the new length when this update is over.
        DispatchQueue.main.async { [self] in
            guard let scroll, let probe, !scroll.isTracking else { return }
            let seen = scroll.bounds.inset(by: scroll.adjustedContentInset)
            let end = length - row.maxY < 80 ? length : row.maxY
            let hidden = min(end - seen.maxY, row.minY - seen.minY)
            if hidden > 0 {
                scroll.setContentOffset(
                    CGPoint(x: scroll.contentOffset.x, y: scroll.contentOffset.y + hidden),
                    animated: !UIAccessibility.isReduceMotionEnabled)
            } else {
                probe.lifted(length - seen.maxY)
            }
        }
    }
}

extension EnvironmentValues {
    @Entry var scrollHand: ScrollHand?
}

extension CoordinateSpaceProtocol where Self == NamedCoordinateSpace {
    /// All of the conversation, with what is off the screen.
    static var conversation: Self { .named("conversation") }
}

/// A row of the conversation that opens under the finger. What follows the end would take it away from there.
struct OpensInPlace: ViewModifier {
    let open: Bool
    @Environment(\.scrollHand) private var hand

    func body(content: Content) -> some View {
        content.onGeometryChange(for: CGRect?.self) { [open] in
            open ? $0.frame(in: .conversation) : nil
        } action: { old, new in
            if old == nil, let new { hand?.opened(new) }
        }
    }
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
            hand.probe = self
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
