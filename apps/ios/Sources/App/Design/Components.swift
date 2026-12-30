// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

/// Feedback on touch down, for anything that can be pressed.
struct PressStyle: ButtonStyle {
    var scale: CGFloat = 0.97
    @Environment(\.accessibilityReduceMotion) private var reduce

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduce ? scale : 1)
            .opacity(configuration.isPressed && reduce ? 0.7 : 1)
            .animation(Motion.press, value: configuration.isPressed)
    }
}

/// The wide capsule buttons. `primary` is the one thing to do on a screen.
struct CapsuleStyle: ButtonStyle {
    enum Kind { case primary, quiet, strong, plain }
    var kind: Kind = .primary
    var height: CGFloat = 54
    var wide = true
    @Environment(\.isEnabled) private var enabled
    @Environment(\.accessibilityReduceMotion) private var reduce

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Type.button)
            // Larger, a word such as "notifications" breaks in two on a small phone.
            .dynamicTypeSize(...DynamicTypeSize.accessibility3)
            .multilineTextAlignment(.center)
            .foregroundStyle(text)
            .padding(.horizontal, Space.m)
            .padding(.vertical, Space.xxs)
            .frame(maxWidth: wide ? .infinity : nil, minHeight: height)
            .background(background, in: Capsule())
            .contentShape(Capsule())
            .scaleEffect(configuration.isPressed && !reduce ? 0.97 : 1)
            .opacity(configuration.isPressed && reduce ? 0.7 : 1)
            .animation(Motion.press, value: configuration.isPressed)
    }

    private var text: Color {
        guard enabled else { return .inkThird }
        switch kind {
        case .primary: return .onSage
        case .quiet, .strong: return .ink
        case .plain: return .sageText
        }
    }

    private var background: Color {
        guard enabled else { return kind == .plain ? .clear : .fill }
        switch kind {
        case .primary: return .sageFill
        case .quiet: return .fill
        case .strong: return .fillStrong
        case .plain: return .clear
        }
    }
}

extension ButtonStyle where Self == CapsuleStyle {
    static var primary: CapsuleStyle { CapsuleStyle(kind: .primary) }
    static var quiet: CapsuleStyle { CapsuleStyle(kind: .quiet) }
    static var plainLink: CapsuleStyle { CapsuleStyle(kind: .plain, height: 44) }
}

/// A round button with one picture. It always has a spoken name.
struct RoundButton: View {
    let symbol: String
    let label: String
    var tint: Color = .inkSecond
    var size: CGFloat = 36
    let action: () -> Void
    @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 15 * min(scale, 1.6), weight: .semibold))
                .foregroundStyle(tint)
                .frame(width: size * min(scale, 1.5), height: size * min(scale, 1.5))
                .background(Color.fill, in: Circle())
                // A comfortable target, whatever the circle's size.
                .frame(minWidth: 44, minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .accessibilityLabel(label)
    }
}

/// The dark block that shows exactly what a program wants to run.
struct CommandBlock: View {
    let text: String
    var limit: Int? = nil

    var body: some View {
        Text(text)
            .font(Type.mono)
            .foregroundStyle(Color.blockText)
            .lineLimit(limit)
            .truncationMode(.tail)
            .codeSize()
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(Space.m)
            .background(Color.block, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
    }
}

/// A heading above a group of rows.
struct SectionTitle: View {
    let text: String
    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text)
            .font(Type.noteStrong)
            .foregroundStyle(.inkThird)
            // As written, also where a list would set its headings in capitals.
            .textCase(nil)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityAddTraits(.isHeader)
    }
}

/// A quiet line that says something is not there yet. Never a full-screen spinner.
struct QuietLine: View {
    let text: String
    var busy = false

    var body: some View {
        HStack(spacing: Space.xs) {
            if busy { ProgressView().controlSize(.mini) }
            Text(text).font(Type.note).foregroundStyle(.inkThird)
        }
        .accessibilityElement(children: .combine)
    }
}

extension View {
    /// A hairline that looks the same at every scale.
    func hairline(_ edge: VerticalEdge, inset: CGFloat = 0, color: Color = .lineSoft) -> some View {
        overlay(alignment: edge == .top ? .top : .bottom) {
            Rectangle().fill(color).frame(height: 0.66).padding(.leading, inset)
        }
    }
}
