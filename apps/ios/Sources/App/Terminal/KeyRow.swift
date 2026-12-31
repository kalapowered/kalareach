// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Esc, Tab, Ctrl, Alt, the arrows and the signs that a phone keyboard hides, the same for every program.
// A swipe along the row only scrolls it.

import SwiftUI

struct KeyRow: View {
    let terminal: TerminalController

    @Environment(AppModel.self) private var model
    @State private var keyboard = false
    @State private var held = false

    var body: some View {
        HStack(spacing: Space.xs) {
            keys.disabled(!terminal.reachable()).opacity(terminal.reachable() ? 1 : 0.4)
            // Always in reach, whatever part of the row shows.
            keyboardKey.padding(.trailing, Space.xs)
        }
        .padding(.vertical, 4)
        .background(Color.ground)
        .hairline(.top)
        .barSize()
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in
            keyboard = true
            model.typing = true
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
            keyboard = false
            model.typing = false
        }
    }

    private var keys: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 6) {
                key("esc", "Escape") { terminal.press("\u{1B}") }
                key("tab", "Tab") { terminal.press("\t") }
                key("⇧tab", "Shift Tab") { terminal.press("\u{1B}[Z") }
                stick("ctrl", "Control", terminal.ctrl) { terminal.tap(ctrl: true) }
                Arrows(press: { terminal.press($0) }, held: $held) { terminal.reachable() }
                // Enter and Shift Tab answer a dialog and change an agent's mode without the keyboard.
                key("⏎", "Enter") { terminal.press("\r") }
                stick("alt", "Alt", terminal.alt) { terminal.tap(ctrl: false) }
                key("^C", "Control C") { terminal.press("\u{03}") }
                key("/", "Slash") { terminal.press("/") }
                key("|", "Pipe") { terminal.press("|") }
                key("~", "Tilde") { terminal.press("~") }
                key("-", "Dash") { terminal.press("-") }
                more
                key(symbol: "doc.on.clipboard", "Paste") { terminal.paste() }
            }
            .padding(.leading, Space.xs)
            .hiddenEndsTakeNoTap()
        }
        .scrollIndicators(.hidden)
        .scrollDisabled(held)
        .fadingEdges()
    }

    private var keyboardKey: some View {
        key(symbol: keyboard ? "keyboard.chevron.compact.down" : "keyboard",
            keyboard ? "Hide keyboard" : "Show keyboard") {
            if terminal.view.isFirstResponder {
                _ = terminal.view.resignFirstResponder()
            } else {
                _ = terminal.view.becomeFirstResponder()
            }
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
            .padding(.horizontal, Space.xxs)
            .frame(minWidth: 44, minHeight: 36)
            .background(on ? Color.sageFill : Color.fill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .frame(minHeight: 44)
            .contentShape(Rectangle())
    }
}
