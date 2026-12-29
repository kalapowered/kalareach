// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Esc, Tab, Ctrl, Alt, the arrows and what the program in front needs. A swipe along the row only
// scrolls it.

import SwiftUI

struct KeyRow: View {
    let terminal: TerminalController
    let session: Session?

    @Environment(AppModel.self) private var model
    @State private var keyboard = false
    @State private var held = false

    var body: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 6) {
                key("esc", "Escape") { terminal.press("\u{1B}") }
                key("tab", "Tab") { terminal.press("\t") }
                key("⇧tab", "Shift Tab") { terminal.press("\u{1B}[Z") }
                stick("ctrl", "Control", terminal.ctrl) { terminal.tap(ctrl: true) }
                Arrows(terminal: terminal, held: $held)
                // Enter and Shift Tab answer a dialog and change an agent's mode without the keyboard.
                key("⏎", "Enter") { terminal.press("\r") }
                stick("alt", "Alt", terminal.alt) { terminal.tap(ctrl: false) }
                ForEach(extras, id: \.name) { extra in
                    key(extra.label, extra.name) { terminal.press(extra.send) }
                }
                more
                key(symbol: "doc.on.clipboard", "Paste") { terminal.paste() }
                key(symbol: keyboard ? "keyboard.chevron.compact.down" : "keyboard",
                    keyboard ? "Hide keyboard" : "Show keyboard") {
                    if terminal.view.isFirstResponder {
                        _ = terminal.view.resignFirstResponder()
                    } else {
                        _ = terminal.view.becomeFirstResponder()
                    }
                }
            }
            .padding(.horizontal, Space.xs)
            .padding(.vertical, 4)
        }
        .scrollIndicators(.hidden)
        .scrollDisabled(held)
        .background(Color.ground)
        .hairline(.top)
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in
            keyboard = true
            model.typing = true
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
            keyboard = false
            model.typing = false
        }
    }

    private var extras: [(label: String, name: String, send: String)] {
        switch session?.app {
        case "claude", "codex":
            [("/", "Slash", "/"), ("^C", "Control C", "\u{03}")]
        case "nano":
            [("^O", "Save", "\u{0F}"), ("^X", "Exit", "\u{18}"), ("^W", "Search", "\u{17}"), ("^K", "Cut line", "\u{0B}")]
        default:
            [("^C", "Control C", "\u{03}"), ("|", "Pipe", "|"), ("~", "Tilde", "~"), ("/", "Slash", "/"), ("-", "Dash", "-")]
        }
    }

    /// The keys a phone keyboard doesn't have.
    private var more: some View {
        Menu {
            Button("Home") { terminal.press(.home) }
            Button("End") { terminal.press(.end) }
            Button("Page Up") { terminal.press("\u{1B}[5~") }
            Button("Page Down") { terminal.press("\u{1B}[6~") }
            Button("Delete forward") { terminal.press("\u{1B}[3~") }
            Menu("Function keys") {
                ForEach(Array(Self.functionKeys.enumerated()), id: \.offset) { number, send in
                    Button("F\(number + 1)") { terminal.press(send) }
                }
            }
        } label: {
            cap(Text("more"))
        }
        .accessibilityLabel("More keys")
    }

    private static let functionKeys = ["OP", "OQ", "OR", "OS", "[15~", "[17~", "[18~", "[19~", "[20~", "[21~", "[23~", "[24~"]
        .map { "\u{1B}" + $0 }

    private func key(_ label: String, _ name: String, action: @escaping () -> Void) -> some View {
        Button(action: action) { cap(Text(label)) }
            .buttonStyle(PressStyle(scale: 0.92))
            .accessibilityLabel(name)
    }

    private func key(symbol: String, _ name: String, action: @escaping () -> Void) -> some View {
        Button(action: action) { cap(Image(systemName: symbol)) }
            .buttonStyle(PressStyle(scale: 0.92))
            .accessibilityLabel(name)
    }

    private func stick(
        _ label: String, _ name: String, _ state: TerminalController.Stick, action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            cap(Text(label), on: state != .off)
                .overlay(alignment: .bottom) {
                    if state == .locked { Capsule().fill(Color.onSage).frame(width: 16, height: 2).padding(.bottom, 7) }
                }
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .accessibilityLabel(name)
        .accessibilityValue(state == .off ? "off" : state == .once ? "on for one key" : "locked")
        .sensoryFeedback(.selection, trigger: state)
    }

    private func cap(_ content: some View, on: Bool = false) -> some View {
        content
            .font(.system(.footnote, design: .monospaced).weight(.semibold))
            .foregroundStyle(on ? Color.onSage : Color.ink)
            .frame(minWidth: 44, minHeight: 36)
            .background(on ? Color.sageFill : Color.fill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .frame(minHeight: 44)
            .contentShape(Rectangle())
    }
}

/// The four arrows as one cluster. A tap sends one, holding one repeats it, and a drag that starts
/// after a short hold moves the cursor step by step. A finger on its way to a scroll does none of it.
private struct Arrows: View {
    let terminal: TerminalController
    /// Set while a finger holds an arrow: the row stays put then.
    @Binding var held: Bool

    @State private var holds = 0
    @State private var repeating: Task<Void, Never>?
    @State private var sent = false
    @State private var dragged: CGSize?
    @State private var released = Date.distantPast

    var body: some View {
        HStack(spacing: 2) {
            arrow(.left, "arrow.left", "Left")
            arrow(.up, "arrow.up", "Up")
            arrow(.down, "arrow.down", "Down")
            arrow(.right, "arrow.right", "Right")
        }
        .sensoryFeedback(.impact(weight: .light), trigger: holds)
    }

    private func arrow(_ direction: TerminalController.Arrow, _ symbol: String, _ name: String) -> some View {
        Button {
            // The end of a hold is not a tap as well.
            if !held, Date.now.timeIntervalSince(released) > 0.2 { terminal.press(direction) }
        } label: {
            Image(systemName: symbol)
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.ink)
                .frame(width: 38, height: 36)
                .background(Color.fill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .frame(minWidth: 40, minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .gesture(Hold(
            began: { begin(direction) },
            moved: move,
            ended: { end(direction, lifted: $0) }))
        .accessibilityLabel(name)
    }

    private func begin(_ direction: TerminalController.Arrow) {
        held = true
        holds += 1
        sent = false
        dragged = nil
        repeating = Task {
            try? await Task.sleep(for: .milliseconds(150))
            while !Task.isCancelled {
                terminal.press(direction)
                sent = true
                try? await Task.sleep(for: .milliseconds(80))
            }
        }
    }

    /// One step for every 14 points across and every 28 up or down.
    private func move(_ by: CGSize) {
        if dragged == nil {
            guard hypot(by.width, by.height) > 6 else { return }
            repeating?.cancel()
            dragged = .zero
        }
        guard var done = dragged else { return }
        while abs(by.width - done.width) >= 14 {
            let right = by.width > done.width
            terminal.press(right ? .right : .left)
            done.width += right ? 14 : -14
        }
        while abs(by.height - done.height) >= 28 {
            let down = by.height > done.height
            terminal.press(down ? .down : .up)
            done.height += down ? 28 : -28
        }
        dragged = done
    }

    private func end(_ direction: TerminalController.Arrow, lifted: Bool) {
        repeating?.cancel()
        // Lifted before anything repeated: that was a slow tap.
        if lifted, !sent, dragged == nil { terminal.press(direction) }
        released = .now
        held = false
    }
}

/// A short hold, then wherever the finger goes. Once it has begun, the scroll view can't take over;
/// a finger that moves first is left to the scroll view.
private struct Hold: UIGestureRecognizerRepresentable {
    let began: () -> Void
    let moved: (CGSize) -> Void
    /// False when the system took the touch away.
    let ended: (Bool) -> Void

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var from = CGPoint.zero

        // The button under the finger has a recogniser of its own, which would hold this one back.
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
            began()
        case .changed:
            moved(CGSize(width: at.x - context.coordinator.from.x, height: at.y - context.coordinator.from.y))
        case .ended: ended(true)
        case .cancelled, .failed: ended(false)
        default: break
        }
    }
}
