// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Lays the terminal out at the session's own size. A wider one pans sideways; once the person types,
// the session takes the phone's size and fits exactly. Pinching changes the text size.

import SwiftTerm
import SwiftUI

struct TerminalSurface: UIViewRepresentable {
    let controller: TerminalController
    /// The size the session has on the machine.
    let size: TermSize?
    let textSize: Double
    /// The phone's own look, which its keyboard keeps.
    let keyboard: ColorScheme

    func makeUIView(context: Context) -> Container {
        let container = Container(controller: controller)
        return container
    }

    func updateUIView(_ container: Container, context: Context) {
        container.sessionSize = size
        container.textSize = textSize
        container.overrideUserInterfaceStyle = context.environment.colorScheme == .dark ? .dark : .light
        container.colours()
        let look: UIKeyboardAppearance = keyboard == .dark ? .dark : .light
        if controller.view.keyboardAppearance != look {
            controller.view.keyboardAppearance = look
            if controller.view.isFirstResponder { controller.view.reloadInputViews() }
        }
        container.setNeedsLayout()
    }

    static func dismantleUIView(_ container: Container, coordinator: ()) {
        container.controller.stop()
    }

    final class Container: UIView, UIGestureRecognizerDelegate {
        let controller: TerminalController
        var sessionSize: TermSize?
        var textSize = TerminalText.usual {
            didSet { if textSize != oldValue { applyFont() } }
        }

        private let pan = UIScrollView()
        private var pinched = 0.0
        private let swipe = UIPanGestureRecognizer()
        /// How far the finger has gone that has not yet made a step of the wheel.
        private var pulled = 0.0

        init(controller: TerminalController) {
            self.controller = controller
            super.init(frame: .zero)
            pan.showsVerticalScrollIndicator = false
            pan.bounces = false
            pan.contentInsetAdjustmentBehavior = .never
            addSubview(pan)
            pan.addSubview(controller.view)
            addGestureRecognizer(UIPinchGestureRecognizer(target: self, action: #selector(pinch)))
            swipe.addTarget(self, action: #selector(turnWheel))
            swipe.delegate = self
            addGestureRecognizer(swipe)
            applyFont()
            colours()
            controller.resized = { [weak self] size in
                guard let self else { return }
                sessionSize = size
                setNeedsLayout()
                layoutIfNeeded()
                // Not the parameter: the controller keeps this closure, and would keep itself by it.
                self.controller.view.layoutIfNeeded()
            }
            controller.showed = { [weak self] in self?.setNeedsLayout() }
            registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Container, _) in self.colours() }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        /// The look that the colours were set for. Setting them again would undo what a program changed in them.
        private var dark: Bool?

        func colours() {
            let dark = traitCollection.userInterfaceStyle == .dark
            guard dark != self.dark else { return }
            self.dark = dark
            let view = controller.view
            view.nativeBackgroundColor = UIColor(Color.tty).resolvedColor(with: traitCollection)
            view.nativeForegroundColor = UIColor(Color.ttyText).resolvedColor(with: traitCollection)
            view.installColors(Ansi.named.map { pair in
                let hex = dark ? pair.dark : pair.light
                let part = { (shift: UInt32) in UInt16((hex >> shift) & 0xFF) * 257 }
                return SwiftTerm.Color(red: part(16), green: part(8), blue: part(0))
            })
            view.caretColor = UIColor(Color.sage).resolvedColor(with: traitCollection)
            backgroundColor = UIColor(Color.tty)
        }

        private func applyFont() {
            let view = controller.view
            // SwiftTerm fits its grid to the view's frame when the font changes, and that frame was
            // measured in the old cells: lines would be cut. With no frame it keeps the grid.
            view.transform = .identity
            view.bounds.size = .zero
            view.font = .monospacedSystemFont(ofSize: textSize, weight: .regular)
            // More than SwiftTerm's 500 lines. It also works out how far the new cells scroll.
            view.changeScrollback(5000)
            setNeedsLayout()
        }

        /// The size of one character cell.
        private var cell: CGSize {
            let terminal = controller.view.getTerminal()
            let optimal = controller.view.getOptimalFrameSize().size
            guard terminal.cols > 0, terminal.rows > 0 else { return CGSize(width: 7, height: 14) }
            return CGSize(width: optimal.width / CGFloat(terminal.cols), height: optimal.height / CGFloat(terminal.rows))
        }

        private let margin: CGFloat = 6

        override func layoutSubviews() {
            super.layoutSubviews()
            let room = bounds.insetBy(dx: margin, dy: 0).size
            guard room.width > 0, room.height > 0 else { return }
            let cell = cell
            let fits = TermSize(
                cols: UInt16(clamping: Int(room.width / cell.width)),
                rows: UInt16(clamping: Int(room.height / cell.height)))
            controller.start(fits: fits)

            let cols = sessionSize.map { $0.cols > 0 ? $0.cols : fits.cols } ?? fits.cols
            let rows = sessionSize.map { $0.rows > 0 ? $0.rows : fits.rows } ?? fits.rows
            // Half a point more, so that rounding never costs a column.
            let size = CGSize(width: CGFloat(cols) * cell.width + 0.5, height: CGFloat(rows) * cell.height + 0.5)
            let scale = min(1, max(0.75, room.height / size.height))
            controller.view.transform = .identity
            controller.view.bounds = CGRect(origin: controller.view.bounds.origin, size: size)
            controller.view.transform = CGAffineTransform(scaleX: scale, y: scale)
            let shown = CGSize(width: size.width * scale, height: size.height * scale)
            // If it is taller than the room, what shows ends at the last row in use: that is where
            // programs write. A wide window turned sideways may have nothing further down.
            let top = min(0, room.height - CGFloat(controller.rowsInUse) * cell.height * scale)
            controller.view.center = CGPoint(x: shown.width / 2, y: top + shown.height / 2)
            pan.frame = bounds.insetBy(dx: margin, dy: 0)
            pan.contentSize = CGSize(width: shown.width, height: room.height)
        }

        override func gestureRecognizerShouldBegin(_ gesture: UIGestureRecognizer) -> Bool {
            guard gesture === swipe else { return super.gestureRecognizerShouldBegin(gesture) }
            let speed = swipe.velocity(in: self)
            // With text selected, a drag moves the end of the selection.
            return abs(speed.y) > abs(speed.x) && controller.turns && !controller.view.hasActiveSelection
        }

        /// The terminal's own pans wait for this one, which gives way at once where it has nothing to do.
        func gestureRecognizer(
            _ gesture: UIGestureRecognizer, shouldBeRequiredToFailBy other: UIGestureRecognizer
        ) -> Bool {
            gesture === swipe && other is UIPanGestureRecognizer && other.view?.isDescendant(of: self) == true
        }

        /// One step of the wheel for each line the finger goes over. Downwards brings what was above.
        @objc private func turnWheel() {
            pulled += swipe.translation(in: self).y
            swipe.setTranslation(.zero, in: self)
            let line = max(cell.height, 8)
            while abs(pulled) >= line, let wheel = controller.wheel {
                wheel(pulled > 0 ? -1 : 1)
                pulled -= pulled > 0 ? line : -line
            }
            // Nor are lines saved up while there is no wheel.
            if swipe.state == .ended || swipe.state == .cancelled || controller.wheel == nil { pulled = 0 }
        }

        @objc private func pinch(_ gesture: UIPinchGestureRecognizer) {
            if gesture.state == .began { pinched = textSize }
            guard gesture.state == .changed else { return }
            let wanted = (pinched * gesture.scale).rounded()
            let clamped = min(max(wanted, TerminalText.range.lowerBound), TerminalText.range.upperBound)
            if clamped != textSize { UserDefaults.standard.set(clamped, forKey: TerminalText.key) }
        }
    }
}
