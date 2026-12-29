// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A full-screen program such as nano as its text: a tap moves the cursor there, a hold picks it up so
// that it follows the finger, and pulling past the top or the bottom scrolls the program. The view
// follows the cursor, unless a hand has just moved it.

import SwiftUI

struct ScreenPane: View {
    let store: ConversationStore
    let screen: ScreenText
    let session: Session?
    /// Counts what the person did that moves the cursor.
    let acted: Int

    @Environment(AppModel.self) private var model
    @AppStorage(TerminalText.key) private var textSize = TerminalText.usual
    @ScaledMetric(relativeTo: .footnote) private var scale: CGFloat = 1
    /// The place the cursor was last sent to while a finger holds it.
    @State private var held: Spot?
    @State private var holds = 0
    @State private var position = ScrollPosition()
    /// What of the text shows, in the text's own coordinates.
    @State private var shown = CGRect.zero
    @State private var scrolling = false
    /// When a hand last scrolled the text.
    @State private var scrolled = Date.distantPast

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
                .frame(
                    minWidth: CGFloat((screen.cursor?.col ?? 0) + 5) * cell.width, maxWidth: .infinity,
                    alignment: .topLeading)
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
            .scrollPosition($position)
            .onScrollPhaseChange { old, new, context in
                scrolling = new != .idle && new != .animating
                if old == .interacting || new == .interacting { scrolled = .now }
                if old == .interacting, new != .interacting { pulled(context.geometry, cell: cell) }
            }
            .onScrollGeometryChange(for: CGRect.self) { geometry in
                // The visible rectangle reaches under the bar and the keyboard.
                let insets = geometry.contentInsets
                let seen = geometry.visibleRect
                return CGRect(
                    x: seen.minX + insets.leading, y: seen.minY + insets.top,
                    width: seen.width - insets.leading - insets.trailing,
                    height: seen.height - insets.top - insets.bottom)
            } action: { old, new in
                shown = new
                if old.size != new.size { follow(cell: cell) }
            }
            .onChange(of: screen.cursor) { follow(cell: cell) }
            .onChange(of: acted) { scrolled = .distantPast }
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
        scrolled = .distantPast
        model.core.moveCursor(
            machine: store.ref.machine, session: store.ref.session, front: front, row: spot.row, col: spot.col)
    }

    /// Brings the cursor's cell into view, with the start of its line where that still shows it.
    private func follow(cell: CGSize) {
        guard let cursor = screen.cursor, held == nil, !scrolling, Date.now.timeIntervalSince(scrolled) > 2,
              shown.width > 0, shown.height > 0
        else { return }
        let at = CGRect(
            x: Space.s + CGFloat(cursor.col) * cell.width, y: Space.s + CGFloat(cursor.row) * cell.height,
            width: cell.width, height: cell.height)
        guard !shown.insetBy(dx: -0.5, dy: -0.5).contains(at) else { return }
        // A few letters stay beside it.
        let beside = 4 * cell.width
        var x = shown.minX
        if at.maxX + beside <= shown.width {
            x = 0
        } else if at.minX < shown.minX {
            x = at.minX - beside
        } else if at.maxX > shown.maxX {
            x = at.maxX + beside - shown.width
        }
        var y = shown.minY
        if at.minY < shown.minY {
            y = at.minY - cell.height
        } else if at.maxY > shown.maxY {
            y = at.maxY + cell.height - shown.height
        }
        position.scrollTo(point: CGPoint(x: max(0, x), y: max(0, y)))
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
