// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A short hold, then wherever the finger goes. Once it has begun, a scroll view can't take over; a
// finger that moves first is left to the scroll view.

import SwiftUI

struct Hold: UIGestureRecognizerRepresentable {
    /// Where the finger is, in the view's own coordinates.
    let began: (CGPoint) -> Void
    /// Where it is now, and how far it is from where the hold began.
    let moved: (CGPoint, CGSize) -> Void
    /// False when the system took the touch away.
    var ended: (Bool) -> Void = { _ in }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var from = CGPoint.zero

        // What is under the finger may have a recogniser of its own, which would hold this one back.
        func gestureRecognizer(
            _: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith _: UIGestureRecognizer
        ) -> Bool { true }
    }

    func makeCoordinator(converter: CoordinateSpaceConverter) -> Coordinator { Coordinator() }

    func makeUIGestureRecognizer(context: Context) -> UILongPressGestureRecognizer {
        let press = UILongPressGestureRecognizer()
        press.delegate = context.coordinator
        press.minimumPressDuration = 0.25
        press.allowableMovement = 8
        return press
    }

    func handleUIGestureRecognizerAction(_ press: UILongPressGestureRecognizer, context: Context) {
        let at = press.location(in: press.view?.window)
        switch press.state {
        case .began:
            context.coordinator.from = at
            began(context.converter.localLocation)
        case .changed:
            let from = context.coordinator.from
            moved(context.converter.localLocation, CGSize(width: at.x - from.x, height: at.y - from.y))
        case .ended: ended(true)
        case .cancelled, .failed: ended(false)
        default: break
        }
    }
}
