// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A full-screen program such as nano as its text: a tap moves the cursor there, a hold picks it up so
// that it follows the finger, and pulling past the top or the bottom scrolls the program.

import SwiftUI

struct ScreenPane: View {
    let store: ConversationStore
    let screen: ScreenText
    let session: Session?

    @Environment(AppModel.self) private var model
    @AppStorage(TerminalText.key) private var textSize = TerminalText.usual
    @ScaledMetric(relativeTo: .footnote) private var scale: CGFloat = 1
    /// The place the cursor was last sent to while a finger holds it.
    @State private var held: Spot?
    @State private var holds = 0

    private var font: UIFont { .monospacedSystemFont(ofSize: textSize * scale, weight: .regular) }
    private var cell: CGSize {
        CGSize(width: ("0" as NSString).size(withAttributes: [.font: font]).width, height: ceil(font.lineHeight))
    }

    var body: some View {
        let cell = cell
        VStack(spacing: 0) {
            ScrollView([.vertical, .horizontal]) {
                ZStack(alignment: .topLeading) {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(screen.rows.enumerated()), id: \.offset) { _, row in
                            Text(Ansi.attributed(row.isEmpty ? " " : row))
                                .font(Font(font))
                                .lineLimit(1)
                                .fixedSize()
                                .frame(height: cell.height, alignment: .leading)
                        }
                    }
                    if let cursor = screen.cursor {
                        Rectangle()
                            .fill(Color.sage.opacity(0.4))
                            .frame(width: cell.width, height: cell.height)
                            .offset(x: CGFloat(cursor.col) * cell.width, y: CGFloat(cursor.row) * cell.height)
                            .accessibilityHidden(true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .topLeading)
                .contentShape(Rectangle())
                .onTapGesture(coordinateSpace: .local) { point in
                    if let spot = spot(point, cell: cell) { move(to: spot) }
                }
                .gesture(Hold(
                    began: { point in
                        holds += 1
                        drag(to: point, cell: cell)
                    },
                    moved: { point, _ in drag(to: point, cell: cell) },
                    ended: { _ in held = nil }))
                .sensoryFeedback(.impact(weight: .light), trigger: holds)
                .padding(Space.s)
            }
            .defaultScrollAnchor(.topLeading)
            .scrollBounceBehavior(.always, axes: .vertical)
            .onScrollPhaseChange { old, new, context in
                if old == .interacting, new != .interacting { pulled(context.geometry, cell: cell) }
            }
            .accessibilityIdentifier("screen-text")
            .accessibilityScrollAction { edge in
                scroll(edge == .top ? -10 : 10)
            }

            if !screen.status.isEmpty {
                Text(screen.status)
                    .font(Type.monoNote.weight(.semibold))
                    .foregroundStyle(.ink)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, Space.xs)
                    .background(Color.fillStrong)
                    .accessibilityIdentifier("screen-status")
            }
        }
        .background(Color.tty)
    }

    private func spot(_ point: CGPoint, cell: CGSize) -> Spot? {
        guard point.x >= 0, point.y >= 0 else { return nil }
        return Spot(row: UInt32(point.y / cell.height), col: UInt32(point.x / cell.width))
    }

    /// Only when the finger reaches another place: each one is a keystroke or several at the computer.
    private func drag(to point: CGPoint, cell: CGSize) {
        guard let spot = spot(point, cell: cell), spot != held else { return }
        held = spot
        move(to: spot)
    }

    private func move(to spot: Spot) {
        guard let front = session?.front else { return }
        model.core.moveCursor(
            machine: store.ref.machine, session: store.ref.session, front: front, row: spot.row, col: spot.col)
    }

    private func pulled(_ geometry: ScrollGeometry, cell: CGSize) {
        let visible = geometry.containerSize.height - geometry.contentInsets.top - geometry.contentInsets.bottom
        let offset = geometry.contentOffset.y + geometry.contentInsets.top
        let beyond = offset - max(0, geometry.contentSize.height - visible)
        let half = Int32(max(1, visible / cell.height / 2))
        if offset < -44 { scroll(-half) } else if beyond > 44 { scroll(half) }
    }

    private func scroll(_ rows: Int32) {
        guard let front = session?.front else { return }
        model.core.scroll(machine: store.ref.machine, session: store.ref.session, front: front, rows: rows)
    }
}
