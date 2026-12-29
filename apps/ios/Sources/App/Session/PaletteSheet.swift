// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every command: the pinned ones first, in an order the person can drag, then the rest by use. Hidden
// ones are at the bottom, one tap from coming back.

import SwiftUI

struct PaletteSheet: View {
    let commands: Commands

    @Environment(\.dismiss) private var dismiss
    @State private var picking: PaletteCommand?

    var body: some View {
        NavigationStack {
            List {
                if !commands.pinned.isEmpty {
                    Section("Pinned") {
                        ForEach(commands.pinned, id: \.command.id) { row($0) }
                            .onMove { from, to in
                                guard let first = from.first else { return }
                                commands.movePin(commands.pinned[first].command, to: to > first ? to - 1 : to)
                            }
                    }
                }
                Section {
                    ForEach(commands.shown.filter { !$0.pinned }, id: \.command.id) { row($0) }
                }
                let hidden = commands.entries.filter(\.hidden)
                if !hidden.isEmpty {
                    Section("Hidden") {
                        ForEach(hidden, id: \.command.id) { entry in
                            HStack {
                                Text(entry.command.name).foregroundStyle(.inkSecond)
                                Spacer()
                                Button("Show") { commands.hide(entry.command, false) }
                                    .buttonStyle(.borderless)
                                    .frame(minHeight: 44)
                            }
                        }
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(Color.sheet)
            .navigationTitle("Commands")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
                if commands.pinned.count > 1 {
                    ToolbarItem { EditButton() }
                }
            }
            .navigationDestination(item: $picking) { command in
                choices(command)
            }
        }
        .presentationDetents([.medium, .large])
        .presentationBackground(Color.sheet)
        .fillAlert(commands)
    }

    private func row(_ entry: PaletteEntry) -> some View {
        let command = entry.command
        return Button {
            switch command.does {
            case .pick: picking = command
            case .fill: commands.run(command)
            default:
                commands.run(command)
                dismiss()
            }
        } label: {
            HStack(spacing: Space.s) {
                Image(systemName: command.symbol ?? "circle.fill")
                    .foregroundStyle(.sageText)
                    .opacity(command.symbol == nil ? 0 : 1)
                    .frame(width: 24)
                Text(command.name).foregroundStyle(.ink)
                Spacer(minLength: Space.xs)
                // What it is in the terminal, for people who know it by that.
                Text(command.hint).font(Type.monoSmall).foregroundStyle(.inkThird)
                if case .pick = command.does {
                    Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.inkThird)
                }
            }
            .frame(minHeight: 32)
            .contentShape(Rectangle())
        }
        .disabled(commands.onItsWay != nil)
        .opacity(commands.onItsWay == nil ? 1 : 0.4)
        .swipeActions(edge: .trailing) {
            Button("Hide") { commands.hide(command, true) }.tint(Color.inkThird)
        }
        .swipeActions(edge: .leading) {
            Button(entry.pinned ? "Unpin" : "Pin") { commands.pin(command, !entry.pinned) }.tint(Color.sageFill)
        }
        .contextMenu {
            Button(entry.pinned ? "Unpin" : "Pin", systemImage: entry.pinned ? "pin.slash" : "pin") {
                commands.pin(command, !entry.pinned)
            }
            Button("Hide", systemImage: "eye.slash") { commands.hide(command, true) }
        }
        .accessibilityIdentifier("palette-\(command.id)")
    }

    @ViewBuilder
    private func choices(_ command: PaletteCommand) -> some View {
        if case .pick(let list, let now) = command.does {
            List(list) { choice in
                Button {
                    commands.run(command, value: choice.id)
                    dismiss()
                } label: {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(choice.name).foregroundStyle(.ink)
                            if !choice.detail.isEmpty {
                                Text(choice.detail).font(Type.note).foregroundStyle(.inkThird)
                            }
                        }
                        Spacer()
                        if choice.id == now { Image(systemName: "checkmark").foregroundStyle(.sageText) }
                    }
                    .frame(minHeight: 32)
                    .contentShape(Rectangle())
                }
            }
            .scrollContentBackground(.hidden)
            .background(Color.sheet)
            .navigationTitle(command.name)
        }
    }
}
