// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

struct MachinesList: View {
    @Environment(AppModel.self) private var model
    @State private var ending: (ref: SessionRef, warning: String)?
    /// Machines whose idle and finished sessions are unfolded.
    @State private var unfolded: Set<String> = []

    /// So many of a machine's sessions always stand there, and quiet ones after them fold into one row.
    private static let standing = 5

    var body: some View {
        List {
            VStack(alignment: .leading, spacing: 0) {
                PageTitle(title: "Machines")
                if let summary {
                    Text(summary)
                        .font(Type.second)
                        .foregroundStyle(.inkSecond)
                        .padding(.horizontal, Space.page)
                        .padding(.top, 2)
                        .accessibilityIdentifier("summary")
                }
            }
            .plainRow()

            if let offer {
                NewAppOffer(card: offer.card, app: offer.app)
                    .plainRow(top: Space.m)
            }

            ForEach(model.shownMachines) { card in
                MachineHeader(card: card)
                    .plainRow(top: Space.l, bottom: Space.xxs)

                let parts: (shown: [Session], folded: [Session]) = card.gone || model.isAway(card) ? ([], []) : split(card)
                ForEach(parts.shown) { session in row(card, session) }
                if !parts.folded.isEmpty {
                    let open = unfolded.contains(card.machine.id)
                    Button {
                        if open { unfolded.remove(card.machine.id) } else { unfolded.insert(card.machine.id) }
                    } label: {
                        HStack(spacing: 0) {
                            Image(systemName: "chevron.down")
                                .font(.caption.weight(.bold))
                                .rotationEffect(.degrees(open ? 0 : -90))
                                .frame(width: Space.gutter)
                            Text("\(parts.folded.count) more, idle or finished").font(Type.second)
                            Spacer()
                        }
                        .foregroundStyle(.inkSecond)
                        .frame(minHeight: 44)
                    }
                    .buttonStyle(RowStyle())
                    .plainRow()
                    .accessibilityIdentifier("folded-\(card.machine.name)")
                    if open { ForEach(parts.folded) { session in row(card, session) } }
                }

                if card.sessions.isEmpty, card.link.isConnected {
                    Text("Nothing runs here yet.")
                        .font(Type.second)
                        .foregroundStyle(.inkThird)
                        .padding(.horizontal, Space.page)
                        .padding(.vertical, Space.xs)
                        .plainRow()
                }
            }

            ForEach(model.newComputers) { device in
                Beside(alignment: .center, spacing: Space.s) {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(device.name).font(Type.machineName).foregroundStyle(.inkThird).lineLimit(2)
                        Text(model.tookThisPhoneOff(device.id) ? "This phone was removed from it" : "Signed in to your account")
                            .font(Type.note).foregroundStyle(.inkThird)
                    }
                } second: {
                    Button("Add") { model.join = JoinRequest(kind: .computer(device)) }
                        .buttonStyle(CapsuleStyle(kind: .quiet, height: 44, wide: false))
                        .accessibilityLabel("Add \(device.name)")
                        .accessibilityIdentifier("add-account-\(device.name)")
                }
                .padding(.horizontal, Space.page)
                .plainRow(top: Space.l, bottom: Space.xxs)
            }

            Button {
                model.pairing = PairingRequest(start: .camera)
            } label: {
                // Not a Label: in a list, its second line goes under the picture.
                HStack(spacing: Space.xs) {
                    Image(systemName: "plus.viewfinder")
                    Text("Add a machine").multilineTextAlignment(.leading)
                }
                .font(Type.secondStrong)
                .foregroundStyle(.sageText)
                .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(PressStyle(scale: 0.99))
            .accessibilityIdentifier("add-machine")
            .padding(.horizontal, Space.page)
            .plainRow(top: Space.l, bottom: Space.m)
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .environment(\.defaultMinListRowHeight, 1)
        .confirmationDialog(
            "End this session?",
            isPresented: Binding(get: { ending != nil }, set: { if !$0 { ending = nil } }),
            titleVisibility: .visible, presenting: ending
        ) { ending in
            Button("End session", role: .destructive) { model.end(ending.ref) }
        } message: {
            Text($0.warning)
        }
        .clears { ending = nil }
    }

    private func row(_ card: MachineCard, _ session: Session) -> some View {
        let ref = SessionRef(machine: card.machine.id, session: session.id)
        return Button {
            model.open(ref)
        } label: {
            SessionRow(card: card, session: session)
        }
        .buttonStyle(RowStyle())
        .plainRow()
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            Button("End") { askToEnd(ref, session) }.tint(Color.danger)
        }
        .contextMenu {
            Button("End session", systemImage: "xmark", role: .destructive) { askToEnd(ref, session) }
        }
        .accessibilityIdentifier("session-\(session.id)")
        .accessibilityAction(named: "End session") { askToEnd(ref, session) }
    }

    /// What needs the person and what works always shows, and so do the ones used last, which the
    /// machine lists next: whoever comes back in the evening looks for those.
    private func split(_ card: MachineCard) -> (shown: [Session], folded: [Session]) {
        let waiting = Set(card.waits.map(\.session))
        let quiet = card.sessions.dropFirst(Self.standing).filter {
            !waiting.contains($0.id) && $0.signal != .working && $0.signal != .needsYou
        }
        guard quiet.count > 1 else { return (card.sessions, []) }
        let ids = Set(quiet.map(\.id))
        return (card.sessions.filter { !ids.contains($0.id) }, quiet)
    }

    /// One at a time, so that the list stays a list.
    private var offer: (card: MachineCard, app: InstalledApp)? {
        for card in model.machines where card.link.isConnected {
            if let app = card.apps.first(where: { $0.new && $0.agent }) { return (card, app) }
        }
        return nil
    }

    /// "1 needs you, 2 working", or nothing.
    private var summary: String? {
        let waiting = Set(model.waitingAsks.map(\.ref))
        let needs = model.machines.filter(\.link.isConnected).flatMap { card in
            card.sessions.filter {
                $0.signal == .needsYou || waiting.contains(SessionRef(machine: card.machine.id, session: $0.id))
            }
        }.count
        let working = model.machines.filter(\.link.isConnected).flatMap(\.sessions).filter { $0.signal == .working }.count
        let parts = [
            needs > 0 ? "\(needs) \(needs == 1 ? "needs" : "need") you" : nil,
            working > 0 ? "\(working) working" : nil,
        ].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: ", ")
    }

    /// With nothing to lose it ends at once. Otherwise ask, and say what is lost.
    private func askToEnd(_ ref: SessionRef, _ session: Session) {
        if let warning = model.endWarning(ref, session) {
            ending = (ref, warning)
        } else {
            model.end(ref)
        }
    }
}

extension View {
    /// A row of the list without the list's own looks.
    func plainRow(top: CGFloat = 0, bottom: CGFloat = 0) -> some View {
        listRowInsets(EdgeInsets(top: top, leading: 0, bottom: bottom, trailing: 0))
            .listRowSeparator(.hidden)
            .listRowBackground(Color.ground)
    }
}

/// A row shows that it was touched at once.
struct RowStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(configuration.isPressed ? Color.fill : .clear)
            .contentShape(Rectangle())
    }
}

private struct MachineHeader: View {
    let card: MachineCard
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type

    var body: some View {
        // A button beside a name in very large text would leave it too little to stay whole.
        let layout = type.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: Space.xs)) : AnyLayout(HStackLayout(spacing: Space.s))
        layout {
            Button {
                model.path.append(.machine(card.machine.id))
            } label: {
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 6) {
                        Text(card.machine.name)
                            .font(Type.machineName)
                            .foregroundStyle(card.asleep ? Color.inkThird : Color.ink)
                            .lineLimit(type.isAccessibilitySize ? 4 : 2)
                            .fixedSize(horizontal: false, vertical: true)
                        Image(systemName: "chevron.right")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.inkThird)
                    }
                    LinkLine(card: card)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(PressStyle(scale: 0.98))
            .accessibilityIdentifier("machine-\(card.machine.name)")

            switch card.link {
            case .away:
                EmptyView()
            case .connected, .connecting, .offline:
                // With one machine "New session" does the same.
                if model.machines.filter({ !$0.gone }).count > 1 {
                    RoundButton(
                        symbol: "plus", label: "Start something on \(card.machine.name)", tint: .sageText, size: 34
                    ) {
                        model.newSession = NewSessionRequest(machine: card.machine.id)
                    }
                    .accessibilityIdentifier("add-\(card.machine.name)")
                }
            case .removed:
                Button("Pair again") { model.pairing = PairingRequest(start: .camera) }
                    .buttonStyle(CapsuleStyle(kind: .quiet, height: 44, wide: false))
            case .updateApp:
                EmptyView()
            }
        }
        .padding(.leading, Space.page)
        .padding(.trailing, Space.s)
    }
}

/// How this phone stands with a machine, in one quiet line.
struct LinkLine: View {
    let card: MachineCard

    var body: some View {
        Group {
            switch card.link {
            case .connected:
                Text(card.machine.updating ? "Updating KalaReach" : Words.os(card.machine.os))
            case .connecting:
                HStack(spacing: 5) {
                    ProgressView().controlSize(.mini)
                    Text("Connecting")
                }
            case .offline:
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Image(systemName: "wifi.slash").font(.caption2).accessibilityHidden(true)
                    Text("Your phone is offline")
                }
            case .away(let since):
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Image(systemName: "moon").font(.caption2)
                    Text("Offline, last seen \(Words.ago(since))")
                }
            case .removed:
                Text("This phone was removed from that computer")
            case .updateApp:
                Text("Update KalaReach on this phone to connect")
                    .foregroundStyle(.danger)
            }
        }
        .font(Type.note)
        .foregroundStyle(.inkThird)
    }
}
