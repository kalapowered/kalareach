// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A full-screen program such as nano as its text: a tap moves the cursor there, or opens the web
// address under the finger. A hold picks the cursor up so that it follows the finger, and pulling past
// the top or the bottom scrolls the program. The view follows the cursor, unless a hand has just
// moved it.

import SwiftUI

struct ScreenPane: View {
    let store: ConversationStore
    let screen: ScreenText
    let session: Session?
    /// A file is being edited, where a tap on an address puts the cursor there as anywhere else.
    let editing: Bool
    /// Counts what the person did that moves the cursor.
    let acted: Int

    @Environment(AppModel.self) private var model
    @Environment(\.openURL) private var openURL
    @Environment(\.displayScale) private var pixels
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
    /// When the view last moved sideways for the cursor. A hand that moves it later keeps it.
    @State private var followed = Date.distantPast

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
                        let found = links
                        ForEach(Array(screen.rows.enumerated()), id: \.offset) { index, row in
                            line(row, links: found[index])
                                .font(Font(font))
                                .lineLimit(1)
                                .fixedSize()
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
                    if let url = address(at: point, cell: cell) {
                        openURL(url)
                    } else if let spot = spot(point, cell: cell) {
                        move(to: spot)
                    }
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

    /// The web addresses of each row. A tap in a file being edited puts the cursor there instead.
    private var links: [[(range: Range<Int>, url: URL)]] {
        let rows = screen.rows.map { Ansi.plain($0) }
        return editing
            ? rows.map { _ in [] } : Links.addresses(inRows: rows, wraps: Set(screen.wraps.map { Int($0) }))
    }

    /// A row of the screen, its web addresses underlined.
    private func line(_ row: String, links found: [(range: Range<Int>, url: URL)]) -> some View {
        var text = Ansi.attributed(row.isEmpty ? " " : row)
        for (range, _) in found {
            let start = text.characters.index(text.startIndex, offsetBy: range.lowerBound)
            let end = text.characters.index(start, offsetBy: range.count)
            text[start..<end].underlineStyle = .single
        }
        let grounds = grounds(of: text)
        text.backgroundColor = nil
        return Text(text)
            .accessibilityActions {
                ForEach(found.map(\.url), id: \.self) { url in
                    Button("Open \(url.absoluteString)") { openURL(url) }
                }
            }
            .frame(height: cell.height, alignment: .leading)
            .background(alignment: .leading) {
                ZStack(alignment: .leading) {
                    ForEach(grounds, id: \.from) { ground in
                        ground.colour.frame(width: ground.to - ground.from).offset(x: ground.from)
                    }
                }
            }
    }

    /// Where a row has a ground that the program sets. It is drawn over the whole height of the row:
    /// under the letters alone it would leave a line of ours between two rows.
    private func grounds(of text: AttributedString) -> [(from: CGFloat, to: CGFloat, colour: Color)] {
        guard text.runs.contains(where: { $0.backgroundColor != nil }) else { return [] }
        var all: [(from: CGFloat, to: CGFloat, colour: Color)] = []
        var before = ""
        var at: CGFloat = 0
        for run in text.runs {
            let from = at
            before += String(text.characters[run.range])
            // On a whole pixel, so that two beside each other leave no line either.
            at = ((before as NSString).size(withAttributes: [.font: font]).width * pixels).rounded() / pixels
            guard let colour = run.backgroundColor else { continue }
            if let last = all.last, last.to == from, last.colour == colour {
                all[all.count - 1].to = at
            } else {
                all.append((from, at, colour))
            }
        }
        return all
    }

    /// The web address drawn under a point.
    private func address(at point: CGPoint, cell: CGSize) -> URL? {
        let row = Int((point.y / cell.height).rounded(.down))
        guard !editing, screen.rows.indices.contains(row) else { return nil }
        let line = Ansi.plain(screen.rows[row])
        // Measured as drawn: a wide character takes more than a column.
        func x(_ end: Int) -> CGFloat { (String(line.prefix(end)) as NSString).size(withAttributes: [.font: font]).width }
        return links[row].first { (x($0.range.lowerBound)...x($0.range.upperBound)).contains(point.x) }?.url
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
        guard held == nil, !scrolling, Date.now.timeIntervalSince(scrolled) > 2, shown.width > 0, shown.height > 0
        else { return }
        guard let cursor = screen.cursor else {
            // What the program shows without one, such as a menu, starts at the left.
            if followed > scrolled { position.scrollTo(point: CGPoint(x: 0, y: shown.minY)) }
            followed = .distantPast
            return
        }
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
        // A line stays beside it, where there is room for one.
        let margin = min(cell.height, max(0, shown.height - cell.height))
        var y = shown.minY
        if at.minY < shown.minY {
            y = at.minY - margin
        } else if at.maxY > shown.maxY {
            y = at.maxY + margin - shown.height
        }
        if x != shown.minX { followed = .now }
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
