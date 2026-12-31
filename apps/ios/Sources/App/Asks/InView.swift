// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Brings a question, or the field that somebody writes in, into view. The questions scroll in their card,
// and the card scrolls in its session or its sheet. SwiftUI's own ways didn't get there: by name not on
// iOS 27, and by height not on iOS 26 while the keyboard is up. So the scroll views are moved themselves.

import SwiftUI

/// Stands behind what is to be seen.
struct InView: UIViewRepresentable {
    enum Place {
        /// Its start comes to the top of what it scrolls in, once.
        case start
        /// It shows whole, and goes on doing so while it grows and the keyboard comes and goes.
        case whole
    }

    /// Whether it is to be seen now.
    let wanted: Bool
    let place: Place
    /// What is written in the field: every letter brings its line back into view.
    var text = ""

    func makeUIView(context: Context) -> Probe { Probe(place) }

    func updateUIView(_ view: Probe, context: Context) {
        view.wanted = wanted
        view.text = text
    }

    final class Probe: UIView {
        private let place: Place
        private var height: CGFloat = 0
        private var asked: ContinuousClock.Instant?
        /// It was asked for before it was on the screen: there is nothing to glide from.
        private var fresh = false
        private var again: Task<Void, Never>?
        var text = "" {
            didSet { if wanted, text != oldValue { soon() } }
        }
        var wanted = false {
            didSet {
                guard wanted, !oldValue else { return }
                asked = .now
                fresh = window == nil
                soon()
            }
        }

        init(_ place: Place) {
            self.place = place
            super.init(frame: .zero)
            isUserInteractionEnabled = false
            accessibilityElementsHidden = true
            NotificationCenter.default.addObserver(
                self, selector: #selector(keyboardMoved), name: UIResponder.keyboardDidChangeFrameNotification,
                object: nil)
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        override func layoutSubviews() {
            super.layoutSubviews()
            guard bounds.height != height else { return }
            height = bounds.height
            if place == .whole { soon() }
        }

        /// A start is asked for once, but the keyboard may go with the same tap, and there is more room then.
        @objc private func keyboardMoved(_: Notification) {
            if place == .whole || asked.map({ $0.duration(to: .now) < .seconds(1) }) == true { soon() }
        }

        /// Once what has just changed is laid out, and a field again when all that glides stands still: the card
        /// and its room change after the keyboard does. Not when somebody has begun to scroll meanwhile.
        private func soon() {
            again?.cancel()
            again = Task { [weak self] in
                self?.bring()
                guard self?.place == .whole, (try? await Task.sleep(for: .milliseconds(400))) != nil else { return }
                if self?.scrolled == false { self?.bring() }
            }
        }

        /// Under a finger, or still on its way from one.
        private var scrolled: Bool {
            var above = superview
            while let view = above {
                if let scroll = view as? UIScrollView, scroll.isTracking || scroll.isDecelerating { return true }
                above = view.superview
            }
            return false
        }

        private func bring() {
            guard wanted || place == .start, window != nil else { return }
            var above = superview
            // How far the scroll views inside have still to go, and how much of this they show at once.
            var ahead: CGFloat = 0
            var high: CGFloat?
            while let view = above {
                above = view.superview
                guard let scroll = view as? UIScrollView else { continue }
                let mine = convert(bounds, to: scroll)
                let inset = scroll.adjustedContentInset
                let now = scroll.contentOffset.y
                let room = scroll.bounds.height - inset.top - inset.bottom
                let shown = min(mine.height, high ?? .infinity)
                // With what stands above a field and the button below it, or at least clear of the edges that
                // fade, as far as there is room.
                let around = place == .start ? (above: 0, below: 0)
                    : [(above: 60, below: 72), (above: 24, below: 24)]
                        .first { shown + CGFloat($0.above + $0.below) <= room } ?? (above: 0, below: 24)
                let start = place == .start ? mine.minY : mine.maxY - shown
                let top = start - CGFloat(around.above) - ahead - inset.top
                let bottom = start + shown + CGFloat(around.below) - ahead - inset.top
                // As little as it takes. What is too high shows its end, where the words go on, or its start.
                let wish = switch place {
                case .start where high == nil: top
                case .start: min(max(now, bottom - room), top)
                case .whole: min(max(now, bottom - room), max(top, bottom - room))
                }
                high = min(shown, room)
                let to = max(-inset.top, min(wish, scroll.contentSize.height + inset.bottom - scroll.bounds.height))
                guard abs(to - now) > 0.5 else { continue }
                scroll.setContentOffset(
                    CGPoint(x: scroll.contentOffset.x, y: to),
                    animated: !fresh && !UIAccessibility.isReduceMotionEnabled)
                // All of its way for a glide, nothing for a jump.
                ahead += to - scroll.contentOffset.y
            }
            fresh = false
        }
    }
}

/// Whether somebody writes in a card of the session: then the card has the room of the commands and the bar.
struct WritesInCard: PreferenceKey {
    static let defaultValue = false
    static func reduce(value: inout Bool, nextValue: () -> Bool) { value = nextValue() || value }
}
