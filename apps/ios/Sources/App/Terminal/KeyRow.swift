// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Esc, Tab, Ctrl, Alt, the arrows and what the program in front needs. A drag along the arrows moves
// the cursor step by step.

import SwiftUI

struct KeyRow: View {
    let terminal: TerminalController
    let session: Session?

    @Environment(AppModel.self) private var model
    @State private var keyboard = false

    var body: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 6) {
                key("esc", "Escape") { terminal.press("\u{1B}") }
                key("tab", "Tab") { terminal.press("\t") }
                stick("ctrl", "Control", terminal.ctrl) { terminal.tap(ctrl: true) }
                stick("alt", "Alt", terminal.alt) { terminal.tap(ctrl: false) }
                Arrows(terminal: terminal)
                ForEach(extras, id: \.name) { extra in
                    key(extra.label, extra.name) { terminal.press(extra.send) }
                }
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
            [("⇧tab", "Shift Tab", "\u{1B}[Z"), ("/", "Slash", "/"), ("^C", "Control C", "\u{03}")]
        case "nano":
            [("^O", "Save", "\u{0F}"), ("^X", "Exit", "\u{18}"), ("^W", "Search", "\u{17}"), ("^K", "Cut line", "\u{0B}")]
        default:
            [("^C", "Control C", "\u{03}"), ("|", "Pipe", "|"), ("~", "Tilde", "~"), ("/", "Slash", "/"), ("-", "Dash", "-")]
        }
    }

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

/// The four arrows as one cluster: tap one, or drag anywhere on them to move step by step.
private struct Arrows: View {
    let terminal: TerminalController
    @State private var moved = CGSize.zero
    @State private var steps = 0

    private let step: CGFloat = 14

    var body: some View {
        HStack(spacing: 2) {
            arrow(.left, "arrow.left", "Left")
            arrow(.up, "arrow.up", "Up")
            arrow(.down, "arrow.down", "Down")
            arrow(.right, "arrow.right", "Right")
        }
        .highPriorityGesture(drag)
        .sensoryFeedback(.selection, trigger: steps)
    }

    private func arrow(_ direction: TerminalController.Arrow, _ symbol: String, _ name: String) -> some View {
        Button { terminal.press(direction) } label: {
            Image(systemName: symbol)
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.ink)
                .frame(width: 38, height: 36)
                .background(Color.fill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .frame(minWidth: 40, minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .accessibilityLabel(name)
    }

    private var drag: some Gesture {
        DragGesture(minimumDistance: 8)
            .onChanged { value in
                let across = value.translation.width - moved.width
                let down = value.translation.height - moved.height
                if abs(across) >= step, abs(across) >= abs(down) {
                    terminal.press(across > 0 ? .right : .left)
                    moved.width += across > 0 ? step : -step
                    steps += 1
                } else if abs(down) >= step {
                    terminal.press(down > 0 ? .down : .up)
                    moved.height += down > 0 ? step : -step
                    steps += 1
                }
            }
            .onEnded { _ in moved = .zero }
    }
}
