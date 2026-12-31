// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The keys of a dialog that are no choices of its menu.

import SwiftUI

/// In one row when they fit, else in rows by what they do, the keys that answer last. In the same
/// order whatever the computer names first, so that a key is where it was. Under a menu's choices
/// they are smaller and none stands out, and only those that move or leave work before the question
/// is read: any other can take a choice.
struct DialogKeys: View {
    let keys: [String]
    let menu: Bool
    let read: Bool
    let sending: String?
    let send: @MainActor (String) -> Void

    var body: some View {
        let sorted = keys.sorted { Self.place($0) < Self.place($1) }
        let groups = [0..<102, 102..<108, 108..<200]
            .map { places in sorted.filter { places.contains(Self.place($0)) } }
            .filter { !$0.isEmpty }
        // iOS 26 may ask for the keys on the thread that it draws a movement with: ViewThatFits measures its
        // later choices late. Swift ends the app there for a closure that belongs to the main actor.
        let one = { @Sendable [menu, read, sending, send] (key: String) in
            DialogKey(name: key, menu: menu, read: read, sending: sending, send: send)
        }
        ViewThatFits(in: .horizontal) {
            // More than five crowd each other, even where they would just fit.
            if sorted.count <= 5 { HStack(spacing: Space.xs) { ForEach(sorted, id: \.self, content: one) } }
            VStack(spacing: Space.xs) {
                ForEach(groups, id: \.self) { @Sendable keys in
                    HStack(spacing: Space.xs) { ForEach(keys, id: \.self, content: one) }
                }
            }
            // A dozen letters, as git asks for each part of a change.
            FlowLayout(spacing: Space.xs) {
                ForEach(sorted, id: \.self) { @Sendable key in one(key).fixedSize() }
            }
        }
        .barSize()
    }

    /// Digits, then y and n, the arrows, and the keys that answer last.
    private static func place(_ key: String) -> Int {
        let order = ["y", "n", "up", "down", "left", "right", "tab", "space", "esc", "ctrl+c", "enter"]
        if let number = Int(key) { return number }
        return order.firstIndex(of: key).map { 100 + $0 } ?? 99
    }
}

private struct DialogKey: View {
    let name: String
    let menu: Bool
    let read: Bool
    let sending: String?
    let send: @MainActor (String) -> Void
    @Environment(\.dynamicTypeSize) private var type

    nonisolated init(name: String, menu: Bool, read: Bool, sending: String?, send: @escaping @MainActor (String) -> Void) {
        self.name = name
        self.menu = menu
        self.read = read
        self.sending = sending
        self.send = send
    }

    private static let harmless: Set = ["up", "down", "left", "right", "tab", "esc", "ctrl+c"]

    var body: some View {
        let (label, spoken) = words
        let enter = name == "enter" && !menu
        let waits = !read && !Self.harmless.contains(name)
        let side = type.isAccessibilitySize ? Space.xs : Space.xxs
        Button {
            send(name)
        } label: {
            ZStack {
                // Wide enough for a finger where the word is short. A minimum on the frame below
                // would let a full row squeeze "Space" out of its shape.
                Color.clear.frame(width: 48 - 2 * side, height: 0)
                if sending == name {
                    ProgressView().tint(enter ? Color.onSage : Color.ink)
                } else {
                    // Never cut: a key that says "Sp..." says nothing.
                    Text(label).lineLimit(1).fixedSize()
                }
            }
            .font(Type.button)
            .foregroundStyle(enter ? Color.onSage : Color.ink)
            .padding(.horizontal, side)
            .frame(maxWidth: .infinity, minHeight: menu ? 44 : 48)
            .background(enter ? Color.sageFill : Color.fillStrong, in: Capsule())
            .contentShape(Capsule())
        }
        .oneAtATime(name, sending: sending)
        .disabled(waits)
        .opacity(waits ? DialogAnswer.unread : 1)
        .accessibilityLabel(spoken)
        .accessibilityIdentifier("key-\(name)")
    }

    private var words: (String, String) {
        switch name {
        case "up": ("↑", "Up")
        case "down": ("↓", "Down")
        case "left": ("←", "Left")
        case "right": ("→", "Right")
        case "enter": ("Enter", "Enter")
        case "esc": ("Esc", "Escape")
        case "tab": ("Tab", "Tab")
        case "space": ("Space", "Space")
        case "ctrl+c": ("Stop", "Stop")
        default: (name, name)
        }
    }
}

extension View {
    /// A key of a dialog. One at a time: the next is for the screen that this one leaves behind.
    func oneAtATime(_ key: String, sending: String?) -> some View {
        buttonStyle(PressStyle(scale: 0.97))
            .disabled(sending != nil && sending != key)
            .opacity(sending != nil && sending != key ? 0.4 : 1)
            .allowsHitTesting(sending == nil)
    }
}
