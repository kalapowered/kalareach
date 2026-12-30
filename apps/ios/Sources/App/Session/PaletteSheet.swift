// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every command in one list, in the order of the rows above the bar. The pinned ones come first, in an
// order the person can drag. Hidden ones are at the bottom, one tap from coming back.

import SwiftUI

struct PaletteSheet: View {
    let commands: Commands

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var type
    @State private var picking: PaletteCommand?
    @State private var find = ""
    /// A command went out while this list was open.
    @State private var sent = false

    private func matches(_ entry: PaletteEntry) -> Bool {
        find.isEmpty || entry.command.name.localizedCaseInsensitiveContains(find)
            || entry.command.hint.localizedCaseInsensitiveContains(find)
    }

    var body: some View {
        NavigationStack {
            List {
                let shown = commands.shown.filter(matches)
                Section {
                    ForEach(shown, id: \.command.id) { entry in
                        row(entry).moveDisabled(!entry.pinned || !find.isEmpty)
                    }
                    .onMove { from, to in
                        guard let moved = from.first.map({ shown[$0] }) else { return }
                        // Only the pinned ones have an order of the person's. Below them is the last place.
                        let before = shown.prefix(to).filter { $0.pinned && $0 != moved }
                        commands.movePin(moved.command, to: before.count)
                    }
                }
                let hidden = commands.entries.filter { $0.hidden && matches($0) }
                if !hidden.isEmpty {
                    Section {
                        ForEach(hidden, id: \.command.id) { entry in
                            Beside(alignment: .center) {
                                Text(entry.command.name).foregroundStyle(.inkSecond)
                            } second: {
                                Button("Show") { commands.hide(entry.command, false) }
                                    .buttonStyle(.borderless)
                                    .frame(minHeight: 44)
                            }
                            .listRowBackground(Color.surface)
                        }
                    } header: {
                        SectionTitle("Hidden")
                    }
                }
            }
            // Without the place that a list keeps for a first heading.
            .contentMargins(.top, Space.xs, for: .scrollContent)
            .scrollContentBackground(.hidden)
            .background(Color.sheet)
            // Why one failed is said here: the conversation's own line is under this sheet.
            .safeAreaInset(edge: .bottom, spacing: 0) { ProblemLine().padding(.bottom, Space.xs) }
            // A short list is found by eye.
            .modifier(Finder(on: commands.entries.count > 12, text: $find))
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
        .presentationDetents(type.isAccessibilitySize ? [.large] : [.medium, .large])
        .presentationBackground(Color.sheet)
        .fillAlert(commands)
        // Only a command that asked for a line of text is still on its way while this is open. Once
        // the computer has it, the list has done its work.
        .onChange(of: commands.onItsWay) { _, now in if now != nil { sent = true } }
        .onChange(of: commands.taken) { _, _ in if sent { dismiss() } }
    }

    private func row(_ entry: PaletteEntry) -> some View {
        let command = entry.command
        let sent = commands.onItsWay == command.id
        return RowButton {
            switch command.does {
            case .pick: picking = command
            case .fill: commands.run(command)
            default:
                commands.run(command)
                dismiss()
            }
        } label: {
            HStack(spacing: Space.s) {
                if commands.entries.contains(where: { $0.command.symbol != nil }) {
                    Image(systemName: command.symbol ?? "circle.fill")
                        // Said here, because the list's own font grows with the text whatever the column says.
                        .font(.body)
                        .foregroundStyle(.sageText)
                        .opacity(command.symbol == nil ? 0 : 1)
                        .iconColumn(24)
                }
                Beside(alignment: .center) {
                    Text(command.name).foregroundStyle(.ink)
                } second: {
                    if sent {
                        ProgressView().controlSize(.small)
                    } else {
                        HStack(spacing: Space.xs) {
                            if entry.pinned {
                                Image(systemName: "pin.fill").font(.caption2).foregroundStyle(.inkThird)
                                    .accessibilityLabel("Pinned")
                            }
                            // What it is in the terminal, for people who know it by that.
                            Text(command.hint).font(Type.monoSmall).codeSize().foregroundStyle(.inkThird)
                        }
                    }
                }
                if !sent, case .pick = command.does {
                    Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.inkThird)
                }
            }
        }
        .disabled(commands.onItsWay != nil)
        .opacity(commands.onItsWay == nil || sent ? 1 : 0.4)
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
                RowButton {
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
                }
            }
            .contentMargins(.top, Space.xs, for: .scrollContent)
            .scrollContentBackground(.hidden)
            .background(Color.sheet)
            .navigationTitle(command.name)
        }
    }
}

/// A row that is one button, on the app's own surface. A list shows the touch only on its own grey.
private struct RowButton<Label: View>: View {
    let action: () -> Void
    @ViewBuilder let label: Label
    @State private var pressed = false

    var body: some View {
        Button(action: action) {
            label
                .frame(maxWidth: .infinity, minHeight: 32, alignment: .leading)
                .padding(.horizontal, Space.page)
                .padding(.vertical, 14)
                .contentShape(Rectangle())
        }
        .buttonStyle(Told(pressed: $pressed))
        .alignmentGuide(.listRowSeparatorTrailing) { $0.width - Space.page }
        .listRowInsets(EdgeInsets())
        .listRowBackground(Color.surface.overlay(pressed ? Color.fill : .clear))
    }

    private struct Told: ButtonStyle {
        @Binding var pressed: Bool

        func makeBody(configuration: Configuration) -> some View {
            configuration.label.onChange(of: configuration.isPressed) { _, now in pressed = now }
        }
    }
}

private struct Finder: ViewModifier {
    let on: Bool
    @Binding var text: String

    func body(content: Content) -> some View {
        if on {
            content
                .searchable(text: $text, placement: .navigationBarDrawer(displayMode: .always), prompt: "Find a command")
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        } else {
            content
        }
    }
}
