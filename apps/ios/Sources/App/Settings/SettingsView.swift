// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI
import UserNotifications

struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.scenePhase) private var phase
    @AppStorage(TerminalText.key) private var textSize = TerminalText.usual
    @State private var notifications: UNAuthorizationStatus?
    @State private var whenDone = true

    var body: some View {
        List {
            PageTitle(title: "Settings", margin: Space.page - Space.m)
                .listRowInsets(EdgeInsets())
                .listRowBackground(Color.ground)
                .listSectionSeparator(.hidden)

            Section {
                NavigationLink(value: Route.account) {
                    if let email = model.account.email {
                        LabeledContent("Signed in", value: email)
                    } else {
                        Text("Sign in")
                    }
                }
                .accessibilityIdentifier("settings-account")
            } header: {
                SectionTitle("Account")
            }
            .cardRows()

            Section {
                Button("Add a machine", systemImage: "plus.viewfinder") {
                    model.pairing = PairingRequest(start: .camera)
                }
            } header: {
                SectionTitle("Machines")
            }
            .cardRows()

            Section {
                switch notifications {
                case .authorized, .provisional, .ephemeral:
                    if let failure = Registration.shared.failure {
                        Label(failure, systemImage: "exclamationmark.triangle").foregroundStyle(.inkSecond)
                        Button("Try again") { Task { await Notifications.refresh(core: model.core) } }
                    } else {
                        LabeledContent("When something needs you", value: "On")
                        // Kept on the phone at once; a computer that is away hears it later.
                        Toggle("When work finishes", isOn: Binding(get: { whenDone }, set: { on in
                            whenDone = on
                            Task { try? await model.core.setNotifyFinished(on: on) }
                        }))
                        .accessibilityIdentifier("notify-finished")
                        ForEach(unreached) { card in
                            Text(card.link == .connected
                                ? "\(card.machine.name) can't send notifications yet."
                                : "\(card.machine.name) can't send notifications yet. Open KalaReach while that computer is on.")
                                .foregroundStyle(.inkSecond)
                        }
                        if unreached.contains(where: { $0.link == .connected }) {
                            Button("Try again") { Task { await Notifications.refresh(core: model.core) } }
                        }
                    }
                    Button("Change in iOS Settings") { openSystemSettings() }
                case .denied:
                    Text("Notifications are off for KalaReach.").foregroundStyle(.inkSecond)
                    Button("Turn on in iOS Settings") { openSystemSettings() }
                default:
                    Button("Turn on notifications") {
                        Task {
                            await Notifications.ask()
                            model.offerAnswered()
                            await check()
                        }
                    }
                }
            } header: {
                SectionTitle("Notifications")
            }
            .cardRows()

            Section {
                Stepper(value: $textSize, in: TerminalText.range, step: 1) {
                    LabeledContent("Text size", value: "\(Int(textSize))")
                }
            } header: {
                SectionTitle("Terminal")
            }
            .cardRows()

            Section {
                Link("Privacy", destination: Brand.privacy)
                Link("Support", destination: Brand.support)
                Link("Source code", destination: Brand.source)
                NavigationLink("Licences") { LicencesView() }
            } header: {
                SectionTitle("About")
            } footer: {
                Text("\(Brand.name) \(version). Free and open source, no account needed.")
                    .font(Type.note)
                    .foregroundStyle(.inkThird)
                    .padding(.top, Space.xs)
            }
            .cardRows()
        }
        .listStyle(.insetGrouped)
        // The title stands where the other page's title does.
        .contentMargins(.horizontal, Space.m, for: .scrollContent)
        .contentMargins(.top, 0, for: .scrollContent)
        .scrollContentBackground(.hidden)
        .background(Color.ground)
        .task(id: phase) { await check() }
    }

    /// Machines that don't have what they need to send notifications, and aren't getting it now.
    private var unreached: [MachineCard] {
        let waiting = Set(model.core.pushWaiting())
        let busy = model.core.pushBusy()
        return model.machines.filter { waiting.contains($0.machine.id) && !(busy && $0.link == .connected) }
    }

    private var version: String {
        let info = Bundle.main.infoDictionary
        return "\(info?["CFBundleShortVersionString"] as? String ?? "") (\(info?["CFBundleVersion"] as? String ?? ""))"
    }

    private func check() async {
        whenDone = model.core.notifiesFinished()
        notifications = await Notifications.status()
    }

    private func openSystemSettings() {
        if let url = URL(string: UIApplication.openNotificationSettingsURLString) { UIApplication.shared.open(url) }
    }
}

private struct LicencesView: View {
    @State private var lines: [Substring] = []

    var body: some View {
        // Half a megabyte of text, so only the lines in view are laid out.
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(lines.indices, id: \.self) { i in
                    Text(lines[i].isEmpty ? " " : lines[i]).font(Type.monoSmall)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(Space.page)
        }
        .background(Color.ground)
        .navigationTitle("Licences")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            if let url = Bundle.main.url(forResource: "Licences", withExtension: "txt"),
               let text = try? String(contentsOf: url, encoding: .utf8) {
                lines = text.split(separator: "\n", omittingEmptySubsequences: false)
            }
        }
    }
}

/// The text size of the terminal, set in Settings or by pinching the terminal.
enum TerminalText {
    static let key = "terminal.text"
    static let usual = 12.0
    static let range = 8.0...24.0
}
