// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One session: its Conversation and its Terminal, one tap apart. A swipe on the title, or its menu,
// moves to the other sessions.

import SwiftUI

enum Pane: String {
    case conversation = "Conversation"
    case terminal = "Terminal"
}

struct SessionView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.accessibilityReduceMotion) private var reduce
    @State private var ref: SessionRef
    @State private var pane = Pane.conversation
    /// Which way the last move between sessions went, so the pages slide that way.
    @State private var forward = true
    /// What to say before it is ended, while that is asked.
    @State private var closing: String?
    @State private var web: WebTarget?
    /// A file that a link in a reply names, while it comes.
    @State private var linked: String?
    @State private var linkedDone = 0.0
    /// This one, among the screens that show a session.
    @State private var screen = UUID()
    /// The width of the window's own buttons, which an iPad has over the header's corner.
    @State private var corner: CGFloat = 0

    init(ref: SessionRef) { _ref = State(initialValue: ref) }

    private var card: MachineCard? { model.card(ref.machine) }

    var body: some View {
        let store = model.conversation(ref)
        let session = model.session(ref) ?? store.session

        VStack(spacing: 0) {
            SessionHeader(
                ref: ref, session: session, screenTitle: store.screen?.title, corner: corner,
                pane: Binding { pane } set: { show($0) }, move: move,
                end: {
                    // One that isn't known is asked about too.
                    let warning = session.map { model.endWarning(ref, $0) } ?? ""
                    if let warning { closing = warning } else { model.end(ref) }
                })
            LinkNotice(link: card?.link ?? store.link)
            if let name = linked?.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last {
                HStack(spacing: Space.s) {
                    let part = linkedDone > 0 ? ", \(linkedDone.formatted(.percent.precision(.fractionLength(0))))" : ""
                    QuietLine(text: "Getting \(name)\(part)", busy: true)
                    Button("Cancel") { linked = nil }
                        .font(Type.noteStrong)
                        .foregroundStyle(.sageText)
                        .frame(minHeight: 44)
                        .accessibilityIdentifier("cancel-getting")
                }
                .barSize()
            }
            ZStack {
                ConversationPane(
                    store: store, session: session, visible: pane == .conversation,
                    openTerminal: { show(.terminal) })
                    .id(ref)
                    .transition(slide)
                    .opacity(pane == .conversation ? 1 : 0)
                    .allowsHitTesting(pane == .conversation)
                    .accessibilityHidden(pane != .conversation)
                if pane == .terminal {
                    TerminalPane(ref: ref, session: session)
                        .id(ref)
                        .transition(.opacity)
                }
            }
            .animation(Motion.fade, value: pane)
        }
        .background(Color.ground.ignoresSafeArea())
        .background {
            // Read from the whole page, which the header can't change. Read from the header, each new
            // layout of it gave another width, and the app stood still.
            if WindowButtons.there {
                Color.clear.onGeometryChange(for: CGFloat.self) { $0.containerCornerInsets.topLeading.width } action: { corner = $0 }
            }
        }
        .opensLinks(of: ref.machine, web: $web) { url in
            // Here a file that a reply names opens as its card would. Any other address opens nothing.
            if url.opensOutside { return .systemAction }
            guard let path = url.computerFile(in: session?.folder ?? "") else { return .discarded }
            linked = path
            return .handled
        }
        .modifier(LinkedFile(machine: ref.machine, path: $linked, done: $linkedDone))
        .toolbar(.hidden, for: .navigationBar)
        .onAppear {
            model.onScreen = ref
            model.shown = ref
            model.inTerminal = pane == .terminal ? ref : nil
            store.follow(for: screen)
        }
        .onChange(of: model.terminalWanted, initial: true) { _, wanted in
            guard wanted == ref else { return }
            model.terminalWanted = nil
            web = nil
            show(.terminal)
        }
        .onChange(of: [pane == .terminal ? ref : nil], initial: true) { _, now in model.inTerminal = now[0] }
        .onDisappear {
            model.typing = false
            // The same session can be in front already, in the screen under this one.
            guard store.leave(screen) else { return }
            if model.inTerminal == ref { model.inTerminal = nil }
            if model.onScreen == ref { model.onScreen = nil }
        }
        .onChange(of: ref) { old, new in
            model.onScreen = new
            model.shown = new
            // The keyboard went with the session that was swiped away.
            model.typing = false
            model.conversation(old).leave(screen)
            // Another page, also of a session that this screen has shown before.
            screen = UUID()
            model.conversation(new).follow(for: screen)
        }
        .onChange(of: store.ended) { _, ended in
            if ended { leave() }
        }
        .confirmationDialog(
            "End this session?",
            isPresented: Binding(get: { closing != nil }, set: { if !$0 { closing = nil } }),
            titleVisibility: .visible, presenting: closing
        ) { _ in
            Button("End session", role: .destructive) { model.end(ref) }
        } message: { warning in
            if !warning.isEmpty { Text(warning) }
        }
        .clears { closing = nil }
    }

    /// The conversation stays behind the terminal, and what is typed there must not go into a field of it.
    private func show(_ next: Pane) {
        if next == .terminal, pane != .terminal { Commands.putKeyboardAway() }
        pane = next
    }

    private var slide: AnyTransition {
        if reduce { return .opacity }
        return .asymmetric(
            insertion: .move(edge: forward ? .trailing : .leading),
            removal: .move(edge: forward ? .leading : .trailing))
    }

    /// One step through the sessions in the order of the first screen.
    private func move(_ to: SessionRef, _ ahead: Bool) {
        guard to != ref else { return }
        forward = ahead
        withAnimation(Motion.either(Motion.sheetOpen, reduce: reduce)) { ref = to }
    }

    private func leave() {
        // Only the screen in front goes, once. After "End session" this one has left already, and
        // what is under it stays.
        if model.shown == ref, case .session? = model.path.last {
            // It was ended somewhere else, so the page must not go without a word.
            let session = model.session(ref) ?? model.conversation(ref).session
            model.problem = "\(session?.displayName ?? "The session") has ended."
            model.path.removeLast()
            model.shown = nil
        }
        model.forget(ref)
    }
}

/// A quiet line while the computer is not there. Never an alert.
struct LinkNotice: View {
    let link: MachineLink

    var body: some View {
        Group {
            switch link {
            case .connected: EmptyView()
            case .connecting: QuietLine(text: "Reconnecting", busy: true)
            case .offline: QuietLine(text: "Your phone is offline")
            case .away(let since): QuietLine(text: "Offline, last seen \(Words.ago(since)). It reconnects by itself.")
            case .removed: QuietLine(text: "This phone was removed from that computer.")
            case .updateApp: QuietLine(text: "Update KalaReach on this phone to connect.")
            }
        }
        .barSize()
        .accessibilityIdentifier("link-notice")
        .padding(.vertical, link == .connected ? 0 : Space.xxs)
        .frame(maxWidth: .infinity)
        .background(link == .connected ? Color.clear : Color.fill)
    }
}

private struct SessionHeader: View {
    let ref: SessionRef
    let session: Session?
    /// The file that a full-screen program has open.
    let screenTitle: String?
    /// How much of the row's start the window's own buttons take.
    let corner: CGFloat
    @Binding var pane: Pane
    let move: (SessionRef, Bool) -> Void
    let end: () -> Void

    @Environment(AppModel.self) private var model
    @Environment(\.accessibilityReduceMotion) private var reduce
    @State private var drag: CGFloat = 0

    private var card: MachineCard? { model.card(ref.machine) }

    var body: some View {
        // Beside the title while the name stays whole; else below it. The corner's width counts before
        // that is chosen: `containerCornerOffset` measures without it, and where the switch then goes
        // below after all, it has no height there and lies under the conversation.
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 2) {
                back
                title
                switcher.fixedSize()
            }
            .padding(.leading, corner)
            VStack(spacing: Space.xxs) {
                HStack(spacing: 2) { back; title }.padding(.leading, corner)
                switcher.padding(.horizontal, Space.s).padding(.leading, 6)
            }
        }
        .padding(.leading, 6)
        .padding(.trailing, Space.s)
        .frame(minHeight: 52)
        .barSize()
        .background(Color.ground)
        .hairline(.bottom)
    }

    private var back: some View {
        Button {
            if !model.path.isEmpty { model.path.removeLast() }
        } label: {
            Image(systemName: "chevron.left")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(.sageText)
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.9))
        .accessibilityLabel("Back")
        .accessibilityIdentifier("back")
    }

    private var file: String? { screenTitle.flatMap { $0.isEmpty ? nil : $0 } }

    private var name: String { file ?? session?.displayName ?? "Session" }

    private var place: String {
        let machine = card?.machine.name ?? ""
        if file != nil, let program = session?.displayName { return "\(program) on \(machine)" }
        let folder = session.map { Words.lastPart($0.folder, home: card?.machine.home ?? "") } ?? ""
        return [folder, machine].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private var title: some View {
        Menu {
            ForEach(model.sessions(from: ref), id: \.card.machine.id) { card, sessions in
                Section(card.machine.name) {
                    ForEach(sessions) { other in
                        let to = SessionRef(machine: card.machine.id, session: other.id)
                        let needs = card.waits.contains { $0.session == other.id }
                        // A menu shows all of a text, however many lines it takes.
                        let quiet = other.quietLine.count > 60 ? other.quietLine.prefix(59) + "…" : other.quietLine[...]
                        let state = needs ? "Needs you"
                            : [other.stateWord, String(quiet)].filter { !$0.isEmpty }.joined(separator: " · ")
                        // The system's own tick is on the session one is in, and nowhere else: the state
                        // is in words, because the list's sign for "done" is a tick too.
                        Toggle(isOn: Binding(get: { to == ref }, set: { _ in move(to, after(to)) })) {
                            Text("\(other.displayName) · \(Words.lastPart(other.folder, home: card.machine.home))")
                            if !state.isEmpty { Text(state) }
                        }
                    }
                }
            }
            Section {
                Button("End session", systemImage: "xmark", role: .destructive, action: end)
            }
        } label: {
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 3) {
                    Text(name).font(Type.name).lineLimit(2).foregroundStyle(.ink).multilineTextAlignment(.leading)
                    Image(systemName: "chevron.down")
                        .font(.caption2.weight(.bold))
                        .foregroundStyle(.inkThird)
                }
                Text(place).font(Type.small).foregroundStyle(.inkThird).lineLimit(1).truncationMode(.middle)
            }
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .offset(x: drag)
        .simultaneousGesture(swipe)
        .accessibilityLabel("\(name), \(place)")
        .accessibilityHint("Shows the other sessions")
        .accessibilityIdentifier("session-title")
        .accessibilityAdjustableAction { direction in
            step(direction == .increment ? 1 : -1)
        }
    }

    /// The title follows the finger a little, then the next session slides in.
    private var swipe: some Gesture {
        DragGesture(minimumDistance: 16)
            .onChanged { value in
                guard abs(value.translation.width) > abs(value.translation.height) else { return }
                drag = reduce ? 0 : value.translation.width * 0.35
            }
            .onEnded { value in
                let thrown = value.predictedEndTranslation.width
                if thrown < -90 { step(1) } else if thrown > 90 { step(-1) }
                withAnimation(Motion.sheetClose) { drag = 0 }
            }
    }

    /// The sessions of the menu, one after the other.
    private var all: [SessionRef] {
        model.sessions(from: ref).flatMap { card, sessions in
            sessions.map { SessionRef(machine: card.machine.id, session: $0.id) }
        }
    }

    private func step(_ by: Int) {
        let all = all
        guard let i = all.firstIndex(of: ref), all.count > 1 else { return }
        move(all[(i + by + all.count) % all.count], by > 0)
    }

    private func after(_ other: SessionRef) -> Bool {
        let all = all
        return (all.firstIndex(of: other) ?? 0) > (all.firstIndex(of: ref) ?? 0)
    }

    private var switcher: some View {
        PaneSwitch(pane: $pane)
    }
}

/// The two faces of a session, as one control.
struct PaneSwitch: View {
    @Binding var pane: Pane
    @Namespace private var slot
    @Environment(\.accessibilityReduceMotion) private var reduce

    var body: some View {
        HStack(spacing: 0) {
            // No ForEach: where the header is measured to fit, iOS 26 may ask one for its rows on another thread
            // than the main one, and Swift ends the app for that.
            side(.conversation)
            side(.terminal)
        }
        .padding(.horizontal, 2)
        .background { Capsule().fill(Color.fill).padding(.vertical, 4) }
        .sensoryFeedback(.selection, trigger: pane)
    }

    private func side(_ item: Pane) -> some View {
        let on = pane == item
        return Button {
            withAnimation(Motion.either(Motion.quick, reduce: reduce)) { pane = item }
        } label: {
            Text(item.rawValue)
                .font(Type.noteStrong)
                .lineLimit(1)
                .minimumScaleFactor(0.7)
                .foregroundStyle(on ? Color.ink : Color.inkSecond)
                .padding(.horizontal, 11)
                .frame(maxWidth: .infinity, minHeight: 44)
                .background {
                    if on {
                        Capsule().fill(Color.segmentOn)
                            .shadow(color: .black.opacity(0.12), radius: 1.5, y: 1)
                            .matchedGeometryEffect(id: "pane", in: slot)
                            .padding(.vertical, 6)
                    }
                }
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle())
        .accessibilityAddTraits(on ? [.isSelected] : [])
        .accessibilityIdentifier("pane-\(item.rawValue.lowercased())")
    }
}
