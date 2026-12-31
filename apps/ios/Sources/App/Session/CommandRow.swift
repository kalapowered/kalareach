// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The commands above the bar, by use from left to right and in two rows where there is room: Stop while
// something works, the commands, and at the end the whole palette.

import SwiftUI

private let gap: CGFloat = 8

struct CommandRow: View {
    let commands: Commands
    let working: Bool
    /// The height is needed for something else, so there is only one row.
    let low: Bool
    /// Under a full-screen program the height stays as the commands change with what it asks, so that
    /// its text doesn't jump.
    let steady: Bool
    /// Nobody can see what Enter would confirm.
    let blind: Bool
    /// What big buttons already offer, so that the rows leave it out.
    var offered: Set<String> = []

    /// The agent's own "Stop" would stand beside ours while it works.
    private var chips: [PaletteEntry] {
        commands.row.filter {
            !offered.contains($0.command.id) && (!working || !$0.command.stops)
        }
    }

    var body: some View {
        HStack(spacing: gap) {
            if working {
                Button(action: commands.stop) { stop }
                    .buttonStyle(PressStyle())
                    .disabled(commands.stopping)
                    .opacity(commands.stopping ? 0.4 : 1)
                    .padding(.leading, Space.s)
                    .accessibilityIdentifier("stop")
            }
            ViewThatFits(in: .horizontal) {
                // All of them beside each other. The room for Stop counts also while nothing works, or
                // they would go to two rows when something starts to.
                HStack(spacing: gap) {
                    rows(two: false).padding(.leading, working ? 0 : Space.s)
                    if !working { stop.hidden() }
                }
                scrolling
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .disabled(commands.onItsWay != nil)
            Button {
                commands.reload()
                commands.openList()
            } label: {
                Image(systemName: "square.grid.2x2")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(.sageText)
                    .frame(width: 36, height: 36)
                    .background(Color.fill, in: Circle())
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(PressStyle(scale: 0.92))
            .disabled(commands.onItsWay != nil)
            .opacity(commands.onItsWay == nil ? 1 : 0.4)
            .padding(.trailing, Space.xs)
            .accessibilityLabel("All commands")
            .accessibilityIdentifier("all-commands")
        }
        .frame(minHeight: 44)
        .barSize()
    }

    private var stop: some View {
        // Its whole name also in the largest text: the others scroll.
        Label("Stop", systemImage: "stop.fill").chip(fill: Color.fillStrong, hit: 44)
            .fixedSize(horizontal: true, vertical: false)
    }

    private var scrolling: some View {
        ScrollViewReader { scroll in
            ScrollView(.horizontal) {
                rows(two: !low)
                    .padding(.leading, working ? 0 : Space.s)
                    .padding(.trailing, Space.xs)
                    .hiddenEndsTakeNoTap()
                    .id("chips")
            }
            .scrollIndicators(.hidden)
            .fadingEdges()
            // Buttons that arrive in front of those already there are not left out of sight.
            .onChange(of: chips.first?.command.id) { _, _ in scroll.scrollTo("chips", anchor: .leading) }
            // One picked from the sheet may be further along.
            .onChange(of: commands.onItsWay) { _, sent in
                if let sent { scroll.scrollTo(sent) }
            }
        }
    }

    private func rows(two: Bool) -> some View {
        let chips = chips
        let places = commands.places(chips.map(\.command))
        let high = two || steady && !low
        return Rows(least: high ? 2 : 1) {
            // iOS 26 may ask for the buttons on the thread that it draws a movement with: ViewThatFits measures
            // its second choice late. Swift ends the app there for a closure that belongs to the main actor.
            ForEach(Array(zip(chips, places).enumerated()), id: \.element.0.command.id) {
                @Sendable [commands, blind] i, chip in
                let shut = blind && chip.0.command.id.hasSuffix("/enter")
                CommandChip(commands: commands, entry: chip.0, hit: high ? 34 + gap : 44)
                    .disabled(shut)
                    .opacity(shut ? 0.4 : 1)
                    .id(chip.0.command.id)
                    .layoutValue(key: Row.self, value: two ? chip.1 : 0)
                    // Read by use, and not one row after the other.
                    .accessibilitySortPriority(Double(-i))
            }
        }
        .accessibilityElement(children: .contain)
    }
}

/// The row that a button stands in.
private struct Row: LayoutValueKey {
    static let defaultValue = 0
}

/// Buttons in rows that are laid out for themselves, so that one that gets wider moves only what is
/// behind it. The buttons bring the gap between the rows along, as part of what a finger can hit.
private struct Rows: Layout {
    /// How many rows there is height for, also when they stand in one: then it is in the middle.
    let least: Int

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        lay(subviews) { _, _, _ in }
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        _ = lay(subviews) { button, at, size in
            button.place(
                at: CGPoint(x: bounds.minX + at.x, y: bounds.minY + at.y), proposal: ProposedViewSize(size))
        }
    }

    /// Every button gets all of its name: what doesn't fit is a scroll away.
    private func lay(_ buttons: Subviews, place: (LayoutSubview, CGPoint, CGSize) -> Void) -> CGSize {
        let sizes = buttons.map { $0.sizeThatFits(.unspecified) }
        let high = sizes.map(\.height).max() ?? 0
        // While something works, all that is left may be of the lower row: they stand in one row then.
        let first = buttons.map { $0[Row.self] }.min() ?? 0
        let used = (buttons.map { $0[Row.self] }.max() ?? 0) + 1 - first
        let top = high * CGFloat(max(0, least - used)) / 2
        var ends = Array(repeating: -gap, count: used)
        for (button, size) in zip(buttons, sizes) {
            let row = button[Row.self] - first
            place(button, CGPoint(x: ends[row] + gap, y: top + high * CGFloat(row)), size)
            ends[row] += gap + size.width
        }
        return CGSize(width: max(0, ends.max() ?? 0), height: high * CGFloat(max(least, used)))
    }
}

/// The choices of a command in a menu, each with a few words on what it does.
struct ChoiceRows: View {
    let choices: [PickChoice]
    let now: String?
    let choose: (String) -> Void

    var body: some View {
        ForEach(choices) { choice in
            // The system ticks one that is on and keeps the tick's room on every row, so the names
            // stand in one line.
            Toggle(isOn: Binding(get: { choice.id == now }, set: { _ in choose(choice.id) })) {
                Text(choice.name)
                if !choice.detail.isEmpty { Text(choice.detail) }
            }
        }
    }
}

private struct CommandChip: View {
    let commands: Commands
    let entry: PaletteEntry
    let hit: CGFloat

    nonisolated init(commands: Commands, entry: PaletteEntry, hit: CGFloat) {
        self.commands = commands
        self.entry = entry
        self.hit = hit
    }

    private var command: PaletteCommand { entry.command }

    var body: some View {
        Group {
            if case .pick(let choices, let now) = command.does {
                Menu {
                    ChoiceRows(choices: choices, now: now) { commands.run(command, value: $0) }
                } label: {
                    label
                }
            } else {
                Button { commands.run(command) } label: { label }
                    .buttonStyle(PressStyle())
            }
        }
        .contextMenu {
            Button(entry.pinned ? "Unpin" : "Pin", systemImage: entry.pinned ? "pin.slash" : "pin") {
                commands.pin(command, !entry.pinned)
            }
            if entry.pinned, let index = commands.pinned.firstIndex(where: { $0.command.id == command.id }) {
                if index > 0 {
                    Button("Move earlier", systemImage: "arrow.left") { commands.movePin(command, to: index - 1) }
                }
                if index < commands.pinned.count - 1 {
                    Button("Move later", systemImage: "arrow.right") { commands.movePin(command, to: index + 1) }
                }
            }
            Button("Hide", systemImage: "eye.slash") { commands.hide(command, true) }
        }
        .accessibilityIdentifier("command-\(command.id)")
    }

    private var label: some View {
        HStack(spacing: 5) {
            if commands.onItsWay == command.id {
                ProgressView().controlSize(.mini)
            } else if let symbol = command.symbol {
                Image(systemName: symbol).font(.footnote)
            }
            Text(command.name)
            if case .pick = command.does {
                Image(systemName: "chevron.up").font(.caption2.weight(.bold)).foregroundStyle(.inkThird)
            }
        }
        .chip(fill: Color.fill, hit: hit)
        .opacity(commands.onItsWay == nil || commands.onItsWay == command.id ? 1 : 0.4)
    }
}

private extension View {
    /// A chip that looks small and is hit over more than it shows.
    func chip(fill: Color, hit: CGFloat) -> some View {
        font(Type.secondStrong)
            .foregroundStyle(.ink)
            .lineLimit(1)
            .padding(.horizontal, Space.s)
            .frame(minHeight: 34)
            .background(fill, in: Capsule())
            .padding(.vertical, (hit - 34) / 2)
            .contentShape(Rectangle())
    }
}
