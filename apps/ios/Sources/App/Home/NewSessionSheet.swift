// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Start something: on which computer, in which folder, what, and with or without a window there.
// The last choices are remembered, so the common case is one tap on the big button.

import SwiftUI

struct NewSessionSheet: View {
    let request: NewSessionRequest

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var type
    @State private var machine = ""
    /// Nothing for a plain terminal.
    @State private var app: String?
    @State private var folder: String?
    @State private var folders: [String] = []
    @State private var other = ""
    @State private var choosingOther = false
    @State private var matches: [String] = []
    @State private var starting = false
    /// Why nothing was started, and with which choice: it isn't said over another one.
    @State private var failure: (words: String, choice: [String?])?
    @State private var allApps = false
    @AppStorage("start.window") private var window = false
    @FocusState private var otherFocused: Bool

    private var card: MachineCard? { model.card(machine) }
    private var chosen: InstalledApp? { card?.apps.first { $0.id == app } }
    /// Where it starts: what is in the field, for as long as that is open.
    private var place: String? { choosingOther && !other.isEmpty ? whole(other) : folder }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: Space.l) {
                    if model.machines.count > 1 { machines }
                    if let card {
                        if card.link.isConnected {
                            folderList(card)
                            apps(card)
                            // With large text the band below would leave this list no room.
                            if type.isAccessibilitySize, card.machine.canShowWindows { windowToggle(card) }
                        } else {
                            QuietLine(text: "\(card.machine.name) isn't answering right now.")
                        }
                    }
                }
                .padding(.horizontal, Space.page)
                .padding(.bottom, Space.m)
            }
            .navigationTitle("New session")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
            .safeAreaInset(edge: .bottom) { startButton }
        }
        .presentationDetents([.large])
        .presentationBackground(Color.sheet)
        .onAppear(perform: begin)
        .task(id: machine) { await load() }
        .task(id: other) { await match() }
    }

    private var machines: some View {
        VStack(spacing: Space.xs) {
            SectionTitle("Machine")
            // One below the other where a name fills the phone: the one that is chosen has to be seen.
            if type.isAccessibilitySize {
                VStack(spacing: Space.xs) { picks }
            } else {
                ScrollView(.horizontal) {
                    HStack(spacing: Space.xs) { picks }
                }
                .scrollIndicators(.hidden)
            }
        }
    }

    private var picks: some View {
        ForEach(model.machines) { card in
            let away = !card.link.isConnected
            Pick(on: card.machine.id == machine) {
                VStack(spacing: 1) {
                    Text(card.machine.name).font(Type.secondStrong).lineLimit(type.isAccessibilitySize ? nil : 1)
                    Text(away ? "Offline" : Words.os(card.machine.os))
                        .font(.caption2)
                        .foregroundStyle(.inkThird)
                }
                .padding(.horizontal, Space.s)
            } action: {
                machine = card.machine.id
            }
            .disabled(card.gone || card.link == .updateApp)
        }
    }

    private func folderList(_ card: MachineCard) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            SectionTitle("Folder").padding(.bottom, Space.xxs)
            ForEach(folders.prefix(4), id: \.self) { path in
                folderRow(path, home: card.machine.home)
            }
            if choosingOther {
                TextField("Folder, for example ~/work", text: $other)
                    .font(Type.mono)
                    .codeSize()
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($otherFocused)
                    .submitLabel(.done)
                    .padding(.horizontal, Space.s)
                    .frame(minHeight: 44)
                    .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
                    .padding(.top, Space.xs)
                    .accessibilityIdentifier("folder-field")
                // A tap goes into a folder and shows what is in it. "Start" uses the one in the field.
                ForEach(matches.prefix(12), id: \.self) { path in
                    openRow(path, home: card.machine.home)
                }
            } else {
                Button {
                    other = "~/"
                    choosingOther = true
                } label: {
                    Label("Another folder", systemImage: "folder")
                        .font(Type.secondStrong)
                        .foregroundStyle(.sageText)
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(PressStyle(scale: 0.99))
                .accessibilityIdentifier("another-folder")
            }
        }
    }

    private func openRow(_ path: String, home: String) -> some View {
        Button {
            other = Words.folder(path, home: home) + "/"
        } label: {
            HStack(spacing: Space.s) {
                Image(systemName: "folder").font(.footnote).foregroundStyle(.inkThird).iconColumn(20)
                Text(Words.folder(path, home: home))
                    .font(Type.mono)
                    .foregroundStyle(.ink)
                    .lineLimit(type.isAccessibilitySize ? nil : 1)
                    .truncationMode(.head)
                    .codeSize()
                Spacer(minLength: 0)
                Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.inkThird)
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(RowStyle())
        .hairline(.bottom, inset: 32)
    }

    private func folderRow(_ path: String, home: String) -> some View {
        Button {
            folder = path
            choosingOther = false
            other = ""
        } label: {
            HStack(spacing: Space.s) {
                Image(systemName: "checkmark")
                    .font(.footnote.weight(.bold))
                    .foregroundStyle(.sageText)
                    .opacity(place == path ? 1 : 0)
                    .iconColumn(20)
                Text(Words.folder(path, home: home))
                    .font(place == path ? Type.mono.weight(.bold) : Type.mono)
                    .foregroundStyle(.ink)
                    .lineLimit(type.isAccessibilitySize ? nil : 1)
                    .truncationMode(.head)
                    .codeSize()
                Spacer(minLength: 0)
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(RowStyle())
        .hairline(.bottom, inset: 32)
        .accessibilityAddTraits(place == path ? [.isSelected] : [])
    }

    /// The programs offered at first: five and a plain terminal. The rest are behind "More".
    private static let shownAtFirst = 5

    private func apps(_ card: MachineCard) -> some View {
        // In the computer's order: what is started most comes first. What is chosen is always there.
        var few = Array(card.apps.prefix(Self.shownAtFirst))
        if let chosen, !few.contains(where: { $0.id == chosen.id }) { few = few.dropLast() + [chosen] }
        return VStack(spacing: Space.xs) {
            // "More" stands beside the title: below the grid it would be under the window switch.
            HStack(spacing: 0) {
                SectionTitle("Start")
                if !allApps, card.apps.count > few.count {
                    Button("More") { allApps = true }
                        .buttonStyle(CapsuleStyle(kind: .plain, height: 44, wide: false))
                        .accessibilityIdentifier("more-apps")
                }
            }
            // With the largest text a name needs the whole width.
            let columns = Array(repeating: GridItem(.flexible(), spacing: Space.xs), count: type.isAccessibilitySize ? 1 : 2)
            LazyVGrid(columns: columns, spacing: Space.xs) {
                ForEach(allApps ? card.apps : few) { installed in
                    Pick(on: app == installed.id) {
                        VStack(spacing: 1) {
                            HStack(spacing: 6) {
                                Text(installed.name).font(Type.secondStrong).lineLimit(2).multilineTextAlignment(.center)
                                if installed.new {
                                    Text("New").font(.caption2.weight(.bold)).foregroundStyle(.sageText)
                                }
                            }
                            // What an alias stands for.
                            if !installed.hint.isEmpty {
                                Text(installed.hint).font(Type.monoSmall).foregroundStyle(.inkThird)
                                    .lineLimit(type.isAccessibilitySize ? nil : 1)
                                    .codeSize()
                            }
                        }
                    } action: {
                        app = installed.id
                        if installed.new { model.core.appSeen(machine: machine, app: installed.id) }
                    }
                    .accessibilityIdentifier("app-\(installed.id)")
                }
                Pick(on: app == nil) {
                    Text("Terminal").font(Type.secondStrong)
                } action: {
                    app = nil
                }
                .accessibilityIdentifier("app-terminal")
            }
            if !card.apps.contains(where: \.agent) {
                Text("Install Claude Code or Codex on this computer, and its button appears here.")
                    .font(Type.note)
                    .foregroundStyle(.inkSecond)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityIdentifier("no-agents")
            }
        }
    }

    private func windowToggle(_ card: MachineCard) -> some View {
        Toggle(isOn: $window) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Open a window on the computer")
                Text(window ? "It opens on \(card.machine.name)'s screen" : "It runs on \(card.machine.name) without a window")
                    .font(Type.note)
                    .foregroundStyle(.inkThird)
            }
        }
        .tint(Color.sage)
        .accessibilityIdentifier("window-toggle")
    }

    private var startButton: some View {
        VStack(spacing: Space.xs) {
            if let failure, failure.choice == [machine, app, place] {
                Text(failure.words).font(Type.noteStrong).foregroundStyle(.danger).multilineTextAlignment(.center)
            }
            // Above the button, where it is in sight however long the list of programs is.
            if !type.isAccessibilitySize, let card, card.link.isConnected, card.machine.canShowWindows {
                windowToggle(card)
            }
            Button(action: start) {
                if starting {
                    HStack(spacing: Space.xs) {
                        ProgressView().tint(Color.onSage)
                        Text("Starting")
                    }
                } else {
                    Text(chosen.map { "Start \($0.name)" } ?? "Open a terminal")
                }
            }
            .buttonStyle(.primary)
            .disabled(starting || card?.link.isConnected != true)
            .accessibilityIdentifier("start")
        }
        .padding(.horizontal, Space.page)
        .padding(.bottom, Space.xs)
        .bottomBand(.sheet)
    }

    private func begin() {
        let last = UserDefaults.standard.string(forKey: "start.machine")
        machine = request.machine
            ?? model.machines.first { $0.machine.id == last && $0.link.isConnected }?.machine.id
            ?? model.machines.first { $0.link.isConnected }?.machine.id
            ?? model.machines.first?.machine.id ?? ""
    }

    private func load() async {
        guard !machine.isEmpty, let card else { return }
        let lastApp = UserDefaults.standard.string(forKey: "start.app.\(machine)")
        app = card.apps.first { $0.id == lastApp }?.id
            ?? (lastApp == "" ? nil : card.apps.first { $0.agent }?.id)
        folder = UserDefaults.standard.string(forKey: "start.folder.\(machine)")
        folders = []
        matches = []
        other = ""
        choosingOther = false
        allApps = false
        let asked = machine
        let recent = (try? await model.core.folders(machine: asked, like: "")) ?? []
        // Another computer may have been picked while this one answered.
        guard asked == machine else { return }
        folders = recent
        // Only the first four show, and what is chosen is one of them.
        if let folder, !recent.prefix(4).contains(folder) { folders.insert(folder, at: 0) }
        // A computer that was never used starts in its home folder, and the sheet says so.
        if folders.isEmpty, !card.machine.home.isEmpty { folders = [card.machine.home] }
        if folder == nil { folder = folders.first }
    }

    private func match() async {
        guard choosingOther, !other.isEmpty else { matches = []; return }
        // Going into a folder lists it at once; typing waits for a pause.
        if !other.hasSuffix("/") { try? await Task.sleep(for: .milliseconds(150)) }
        guard !Task.isCancelled else { return }
        // The computer knows what "~" stands for there.
        let asked = machine
        let found = (try? await model.core.folders(machine: asked, like: other)) ?? []
        guard !Task.isCancelled, asked == machine else { return }
        matches = found
    }

    private func whole(_ path: String) -> String {
        // A whole path typed after the "~/" that the field starts with is that path.
        let typed = path.hasPrefix("~//") ? path.dropFirst(2) : path[...]
        var full = typed.hasPrefix("~") ? (card?.machine.home ?? "~") + typed.dropFirst() : String(typed)
        // "C:/" is a drive's top folder; "C:" is something else.
        while full.count > 1, full.hasSuffix("/"), !full.hasSuffix(":/") { full.removeLast() }
        return full
    }

    private func start() {
        guard !starting else { return }
        starting = true
        failure = nil
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        let show = window && card?.machine.canShowWindows == true
        let (machine, app, place) = (machine, app, place)
        Task {
            do {
                try await model.start(machine: machine, app: app, folder: place, window: show)
            } catch {
                let words = Trouble.words(error)
                failure = (words, [machine, app, place])
                AccessibilityNotification.Announcement(words).post()
                starting = false
            }
        }
    }
}

/// A choice among a few, drawn as a soft tile.
struct Pick<Content: View>: View {
    let on: Bool
    @ViewBuilder let content: Content
    let action: () -> Void
    @Environment(\.isEnabled) private var enabled

    init(on: Bool, @ViewBuilder content: () -> Content, action: @escaping () -> Void) {
        self.on = on
        self.content = content()
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            content
                .foregroundStyle(enabled ? Color.ink : Color.inkThird)
                .frame(maxWidth: .infinity, minHeight: 52)
                .background(on ? Color.sageTint : Color.fill,
                            in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
                .overlay {
                    if on {
                        RoundedRectangle(cornerRadius: Radius.block, style: .continuous)
                            .strokeBorder(Color.sage, lineWidth: 1.5)
                    }
                }
        }
        .buttonStyle(PressStyle())
        .accessibilityAddTraits(on ? [.isSelected] : [])
    }
}
