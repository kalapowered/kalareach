// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The row of commands above the bar: Stop while something works, the commands by use, and at the end
// the whole palette.

import SwiftUI

struct CommandRow: View {
    let commands: Commands
    let working: Bool
    /// What big buttons already offer, so that the row leaves it out.
    var offered: Set<String> = []


    /// The agent's own "Stop" would stand beside ours while it works.
    private var chips: [PaletteEntry] {
        commands.row.filter {
            !offered.contains($0.command.id) && (!working || !commands.stops.contains($0.command.id))
        }
    }

    var body: some View {
        HStack(spacing: 6) {
            if working {
                Button(action: commands.stop) {
                    Label("Stop", systemImage: "stop.fill")
                        .chip(fill: Color.fillStrong)
                }
                .buttonStyle(PressStyle())
                .disabled(commands.stopping)
                .opacity(commands.stopping ? 0.4 : 1)
                .padding(.leading, Space.s)
                .accessibilityIdentifier("stop")
            }
            ScrollViewReader { row in
                ScrollView(.horizontal) {
                    HStack(spacing: 6) {
                        ForEach(chips, id: \.command.id) { entry in
                            CommandChip(commands: commands, entry: entry)
                                .id(entry.command.id)
                        }
                    }
                    // The row scrolls, so no button gives up any of its name. Without this the first
                    // one can come out as "Q…" when the row changes under an open keyboard.
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(.leading, working ? 0 : Space.s)
                    .padding(.trailing, Space.xs)
                    .id("chips")
                }
                .scrollIndicators(.hidden)
                .fadingEdges()
                // Buttons that arrive in front of those already there are not left out of sight.
                .onChange(of: chips.first?.command.id) { _, _ in row.scrollTo("chips", anchor: .leading) }
                // One picked from the sheet may be further along the row.
                .onChange(of: commands.onItsWay) { _, sent in
                    if let sent { row.scrollTo(sent) }
                }
            }
            .disabled(commands.onItsWay != nil)
            Button {
                commands.reload()
                commands.listOpen = true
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
        .chip(fill: Color.fill)
        .opacity(commands.onItsWay == nil || commands.onItsWay == command.id ? 1 : 0.4)
    }
}

private extension View {
    /// A chip that looks small and is as easy to hit as any button.
    func chip(fill: Color) -> some View {
        font(Type.secondStrong)
            .foregroundStyle(.ink)
            .lineLimit(1)
            .padding(.horizontal, Space.s)
            .frame(minHeight: 34)
            .background(fill, in: Capsule())
            .frame(minHeight: 44)
            .contentShape(Rectangle())
    }
}
