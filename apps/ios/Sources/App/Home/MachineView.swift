// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One computer: what runs on it, which phones can get in, its one setting, and removing it.

import SwiftUI

struct MachineView: View {
    let machine: String

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var phones: [Phone]?
    @State private var phonesFailure: String?
    @State private var renaming = false
    @State private var name = ""
    @State private var removing = false
    @State private var removingPhone: Phone?
    @State private var adding = false

    private var card: MachineCard? { model.card(machine) }

    /// The agent started here last, or else the first there is.
    private func agent(_ card: MachineCard) -> InstalledApp? {
        let last = UserDefaults.standard.string(forKey: "start.app.\(machine)")
        return card.apps.first { $0.agent && $0.id == last } ?? card.apps.first(where: \.agent)
    }

    var body: some View {
        Group {
            if let card {
                list(card)
            } else {
                Color.ground
            }
        }
        // The name heads the page itself, so the bar stays empty.
        .navigationTitle(card?.machine.name ?? "")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItem(placement: .principal) { Color.clear.frame(width: 1, height: 1) } }
        .onAppear { if card == nil { dismiss() } }
        .onChange(of: card == nil) { _, gone in if gone { dismiss() } }
    }

    /// Under the name: its system, or why it can't be reached.
    private func standing(_ card: MachineCard) -> Text {
        switch card.link {
        case .connected:
            Text(card.machine.updating ? "Updating KalaReach" : card.machine.system)
        case .connecting: Text("Connecting")
        case .offline: Text("\(Image(systemName: "wifi.slash")) Your phone is offline")
        case .away(let since): Text("\(Image(systemName: "moon")) Offline, last seen \(Words.ago(since))")
        case .removed: Text("This phone was removed from that computer")
        case .updateApp: Text("Update KalaReach on this phone to connect")
        }
    }

    private func list(_ card: MachineCard) -> some View {
        List {
            VStack(alignment: .leading, spacing: 6) {
                Text(card.machine.name).font(Type.pageTitle).accessibilityAddTraits(.isHeader)
                standing(card).font(Type.second).foregroundStyle(.inkSecond)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, Space.page - Space.m)
            // A row's corners are round and cut what stands in them.
            .padding(.top, Space.xxs)
            .padding(.bottom, Space.s)
            .listRowInsets(EdgeInsets())
            .listRowBackground(Color.ground)
            .listSectionSeparator(.hidden)

            // Nothing runs there yet: the agent used last starts in one tap.
            if card.link.isConnected, card.sessions.isEmpty, let agent = agent(card) {
                Section {
                    StartButton(machine: machine, app: agent)
                        .buttonStyle(.primary)
                        .listRowInsets(EdgeInsets())
                        .listRowBackground(Color.clear)
                        .accessibilityIdentifier("start-agent")
                }
            }

            if card.asleep {
                Section {
                    Text("It reconnects by itself when it is back online.")
                        .font(Type.second)
                        .foregroundStyle(.inkSecond)
                        .accessibilityIdentifier("asleep")
                }
                .cardRows()
            }

            if !card.sessions.isEmpty, !card.gone {
                Section {
                    ForEach(card.sessions) { session in
                        Button {
                            model.open(SessionRef(machine: machine, session: session.id))
                        } label: {
                            SessionRow(card: card, session: session, divided: false)
                        }
                        .buttonStyle(RowStyle())
                        .listRowInsets(EdgeInsets())
                    }
                } header: {
                    SectionTitle(card.asleep ? "What it last had" : "Running")
                }
                .cardRows()
            }

            if card.link.isConnected {
                Section {
                    if let phones {
                        ForEach(phones) { phone in
                            phoneRow(phone)
                        }
                    } else if let phonesFailure {
                        Text(phonesFailure).font(Type.second).foregroundStyle(.inkThird)
                    } else {
                        QuietLine(text: "Asking \(card.machine.name)", busy: true)
                    }
                    Button("Add a phone") { adding = true }
                        .foregroundStyle(.sageText)
                } header: {
                    SectionTitle("Phones that can get in")
                }
                .cardRows()

                Section {
                    Toggle(isOn: awake(card)) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Stay awake on battery")
                            Text("So you can reach it when it is not plugged in.")
                                .font(Type.note)
                                .foregroundStyle(.inkThird)
                        }
                    }
                    .tint(Color.sage)
                    Button("Rename") {
                        name = card.machine.name
                        renaming = true
                    }
                }
                .cardRows()
            }

            Section {
                DisclosureGroup("Details") {
                    LabeledContent("System", value: card.machine.system)
                    LabeledContent("kr", value: card.machine.version)
                }
                Button("Remove \(card.machine.name)") { removing = true }
                    .foregroundStyle(.danger)
                    .accessibilityIdentifier("remove-machine")
            }
            .cardRows()
        }
        // The name stands where the other pages' titles do.
        .contentMargins(.horizontal, Space.m, for: .scrollContent)
        .contentMargins(.top, 0, for: .scrollContent)
        .scrollContentBackground(.hidden)
        .background(Color.ground)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: Space.xs) {
                ProblemLine()
                if card.link.isConnected {
                    Button {
                        model.newSession = NewSessionRequest(machine: machine)
                    } label: {
                        // With a long name or large text the button would fill the screen, and the
                        // page already says which computer this is.
                        ViewThatFits(in: .horizontal) {
                            Text("New session on \(card.machine.name)").fixedSize()
                            Text("New session")
                        }
                    }
                    .buttonStyle(.primary)
                    .padding(.horizontal, Space.page)
                    .padding(.bottom, Space.xs)
                    .accessibilityIdentifier("new-session-here")
                } else if card.gone {
                    Button("Pair again") { model.pairing = PairingRequest(start: .camera) }
                        .buttonStyle(.primary)
                        .padding(.horizontal, Space.page)
                        .padding(.bottom, Space.xs)
                }
            }
            .bottomBand()
        }
        .task(id: card.link.isConnected) { await loadPhones() }
        // A phone may have been added or removed elsewhere while the app was away.
        .onChange(of: scenePhase) { _, phase in if phase == .active { Task { await loadPhones() } } }
        .alert("Add a phone", isPresented: $adding) {
        } message: {
            Text("On \(card.machine.name), type \(Words.typed("kr pair")) and point the other phone at the code.")
        }
        .alert("Rename this machine", isPresented: $renaming) {
            TextField("Name", text: $name)
            Button("Rename") {
                let new = name.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !new.isEmpty else { return }
                model.attempt { try await model.core.renameMachine(machine: machine, name: new) }
            }
            Button("Cancel", role: .cancel) {}
        }
        .confirmationDialog(
            "Remove \(card.machine.name) from this phone? You can pair it again.",
            isPresented: $removing, titleVisibility: .visible
        ) {
            Button("Remove \(card.machine.name)", role: .destructive) {
                model.attempt {
                    try await model.core.removeMachine(machine: machine)
                    await WebStores.keep(only: model.core.machines().map(\.machine.id))
                }
            }
        }
        .confirmationDialog(
            "\(removingPhone?.name ?? "That phone") can no longer reach \(card.machine.name).",
            isPresented: Binding(get: { removingPhone != nil }, set: { if !$0 { removingPhone = nil } }),
            titleVisibility: .visible, presenting: removingPhone
        ) { phone in
            Button("Remove \(phone.name)", role: .destructive) { remove(phone) }
        }
        .clears { (adding, renaming, removing, removingPhone) = (false, false, false, nil) }
    }

    private func phoneRow(_ phone: Phone) -> some View {
        Beside(alignment: .center, spacing: Space.s) {
            VStack(alignment: .leading, spacing: 2) {
                Text(phone.this ? "This phone" : phone.name).lineLimit(2)
                Text(seen(phone)).font(Type.note).foregroundStyle(.inkThird)
            }
        } second: {
            if !phone.this {
                Button("Remove") { removingPhone = phone }
                    .foregroundStyle(.danger)
                    .buttonStyle(.borderless)
                    .accessibilityLabel("Remove \(phone.name)")
            }
        }
    }

    private func seen(_ phone: Phone) -> String {
        if phone.this { return "Paired \(Words.ago(phone.paired))" }
        if phone.here { return "Connected now" }
        if let seen = phone.seen { return "Last used \(Words.ago(seen))" }
        return "Paired \(Words.ago(phone.paired))"
    }

    private func awake(_ card: MachineCard) -> Binding<Bool> {
        Binding {
            card.machine.settings.awakeOnBattery
        } set: { on in
            model.attempt {
                try await model.core.setSettings(machine: machine, settings: MachineSettings(awakeOnBattery: on))
            }
        }
    }

    private func loadPhones() async {
        guard card?.link.isConnected == true else {
            return
        }
        do {
            phones = try await model.core.phones(machine: machine)
            phonesFailure = nil
        } catch {
            phonesFailure = Trouble.words(error)
        }
    }

    private func remove(_ phone: Phone) {
        model.attempt {
            try await model.core.removePhone(machine: machine, phone: phone.id)
            await loadPhones()
        }
    }
}
