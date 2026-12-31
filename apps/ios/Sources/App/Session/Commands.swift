// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Running a command of the palette: at once, after picking one of its choices, or after a line of
// text.

import SwiftUI

/// The palette of one session and what can be done with it.
@MainActor @Observable
final class Commands {
    let ref: SessionRef
    private(set) var entries: [PaletteEntry] = []
    /// The command on its way to the computer. Meanwhile the palette takes no taps.
    private(set) var onItsWay: String?
    /// Counts what the person pressed, keys too, after which a screen follows its cursor again.
    private(set) var pressed = 0
    @ObservationIgnored private var taps = 0
    /// The command waiting for its line of text.
    var filling: PaletteCommand?
    var fill = ""
    /// The program in front when the line was asked for. It is the one the line is for.
    @ObservationIgnored private var fillingFor: UInt64?
    /// A line that the computer refused, or that a tapped notification put away, for the next try of its command.
    @ObservationIgnored private var unsent: (command: String, line: String)?

    @ObservationIgnored private let model: AppModel

    init(model: AppModel, ref: SessionRef) {
        self.model = model
        self.ref = ref
        // What was used since the last time takes its new place now, and not while this is shown.
        entries = model.core.openPalette(machine: ref.machine, session: ref.session)
    }

    /// Counts the commands that the computer took, for the list that closes on one.
    private(set) var taken = 0
    /// The whole list is open over the session.
    var listOpen = false

    func openList() {
        Self.putKeyboardAway()
        listOpen = true
    }

    /// The list and the box for a line go. What was typed there comes back with the command.
    func close() {
        if let filling { unsent = (filling.id, fill) }
        filling = nil
        listOpen = false
    }

    /// A field gives up the keyboard before the list, a box or the terminal comes over it: the list needs
    /// the room, and what is typed for the others would go into the field. It has to be gone before they
    /// come. iOS hands it back to a field that still had it then, unseen, and an ask that waits for
    /// the person to stop typing would never come up. Not from an observer of what opens them: SwiftUI
    /// may draw while the field lets go, sees nothing changed yet, and never brings up the box.
    static func putKeyboardAway() {
        UIApplication.shared.sendAction(
            #selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
    }

    func reload() {
        entries = model.core.palette(machine: ref.machine, session: ref.session)
    }

    var shown: [PaletteEntry] { entries.filter { !$0.hidden } }

    /// Commands that start a program, shown as big buttons in an empty shell: what the computer can
    /// start, and the person's aliases that it puts with them.
    var starts: [PaletteCommand] { shown.map(\.command).filter { $0.id.hasPrefix("start/") || $0.start } }

    /// What has a place in the row of buttons. Most aliases are only in the whole list.
    var row: [PaletteEntry] { shown.filter(\.row) }

    /// The row of each command, upper or lower, for as long as the session is open: one that comes or
    /// goes in front of the others would else send each of them to the other row.
    @ObservationIgnored private var rows: [String: Int] = [:]

    /// The first one is in the upper row, the second under it, the third beside the first. The agent's own
    /// Stop is above and doesn't count: it is there only at times, and the others keep their rows.
    func places(_ commands: [PaletteCommand]) -> [Int] {
        var filled = [0, 0]
        return commands.map { command in
            if command.stops { return 0 }
            let row = rows[command.id] ?? (filled[1] < filled[0] ? 1 : 0)
            rows[command.id] = row
            filled[row] += 1
            return row
        }
    }

    /// What our Stop runs, or nil where the computer offers none. A shell takes its own all the time and
    /// leaves it out of its list for the sake of our button.
    var toStop: String? {
        model.session(ref)?.kind == .shell ? "shell/stop" : entries.first { $0.command.stops }?.command.id
    }

    func run(_ command: PaletteCommand, value: String? = nil) {
        guard onItsWay == nil else { return }
        var front = model.session(ref)?.front ?? model.conversation(ref).session?.front
        if case .fill = command.does {
            guard value != nil else {
                Self.putKeyboardAway()
                fill = unsent?.command == command.id ? unsent?.line ?? "" : ""
                fillingFor = front
                filling = command
                return
            }
            front = fillingFor
        }
        guard let front else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        pressed += 1
        if command.isKey { return key(command, front) }
        taps += 1
        let tap = taps
        onItsWay = command.id
        // Never longer than this, however long the computer takes.
        Task {
            try? await Task.sleep(for: .seconds(5))
            self.free(tap)
        }
        Task { [model, ref] in
            let tapped = ContinuousClock.now
            do {
                try await answered {
                    try await model.core.run(
                        machine: ref.machine, session: ref.session, front: front, command: command.id, value: value)
                }
                // Long enough that a second tap can't be taken for the first.
                try? await Task.sleep(until: tapped + .seconds(1))
                // What was said about one that failed is over.
                model.problem = nil
                if self.unsent?.command == command.id { self.unsent = nil }
                self.reload()
                self.taken += 1
            } catch {
                model.problem = Trouble.words(error)
                if case .fill = command.does, let value { self.unsent = (command.id, value) }
            }
            self.free(tap)
        }
    }

    /// A key is one step through a menu and the next one follows at once, so nothing is greyed.
    private func key(_ command: PaletteCommand, _ front: UInt64) {
        Task { [model, ref] in
            do {
                try await answered {
                    try await model.core.run(
                        machine: ref.machine, session: ref.session, front: front, command: command.id, value: nil)
                }
            } catch {
                model.problem = Trouble.words(error)
            }
        }
    }

    /// Says that a computer hasn't answered, from 5 s after a tap until the answer or the failure:
    /// the call has left the phone, so the core waits for it far longer than a person does.
    private func answered(_ call: () async throws -> Void) async throws {
        let name = model.card(ref.machine)?.machine.name ?? "The computer"
        let late = Task { [model] in
            guard (try? await Task.sleep(for: .seconds(5))) != nil else { return false }
            model.slow.append(name)
            return true
        }
        defer {
            late.cancel()
            Task { [model] in
                if await late.value, let i = model.slow.firstIndex(of: name) { model.slow.remove(at: i) }
            }
        }
        try await call()
    }

    /// Only the tap that greyed the palette may bring it back.
    private func free(_ tap: Int) {
        if tap == taps { onItsWay = nil }
    }

    /// Stop was just tapped: a second tap would send the key again.
    private(set) var stopping = false

    func stop() {
        guard !stopping, let session = model.session(ref), let own = toStop else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        stopping = true
        Task {
            try? await Task.sleep(for: .seconds(1))
            stopping = false
        }
        model.interrupt(ref)
        Task { [model, ref] in
            do {
                try await answered {
                    try await model.core.run(
                        machine: ref.machine, session: ref.session, front: session.front,
                        command: own, value: nil)
                }
            } catch {
                model.problem = Trouble.words(error)
            }
        }
    }

    func pin(_ command: PaletteCommand, _ pinned: Bool) {
        model.core.pin(command: command.id, pinned: pinned)
        arranged()
    }

    func hide(_ command: PaletteCommand, _ hidden: Bool) {
        model.core.hide(command: command.id, hidden: hidden)
        arranged()
    }

    /// Moves a pinned command to a place among the pinned ones.
    func movePin(_ command: PaletteCommand, to: Int) {
        model.core.movePin(command: command.id, to: UInt32(max(0, to)))
        arranged()
    }

    /// The person put them in order, so they are laid out anew. A move by one place would else often
    /// change nothing that can be seen.
    private func arranged() {
        rows = [:]
        reload()
    }

    var pinned: [PaletteEntry] { shown.filter(\.pinned) }
}

extension PaletteCommand {
    /// One of the person's own shell aliases.
    var isAlias: Bool { id.hasPrefix("alias/") }

    /// It asks for nothing before it runs.
    private var runs: Bool { if case .run = does { true } else { false } }

    /// It stops what runs. A skill, an alias or a program of the person's own may be called "stop" too.
    var stops: Bool { runs && !isAlias && !start && !id.hasPrefix("start/") && id.drop { $0 != "/" } == "/stop" }

    /// It stands for a key of the keyboard and does no more than that key. An "up" that starts something
    /// has another hint.
    var isKey: Bool {
        let parts = id.split(separator: "/")
        return runs && parts.count == 2 && Self.keys[String(parts[1])] == hint
    }

    private static let keys = [
        "up": "↑", "down": "↓", "left": "←", "right": "→", "word-left": "^←", "word-right": "^→",
        "tab": "⇥", "escape": "Esc",
    ]

    /// What stops has its square also from an older computer, which names no picture.
    var symbol: String? { Picture.symbol(icon) ?? (stops ? Picture.symbol("stop") : nil) }
}

/// The pictures that the machine has names for, on buttons and in the rows of a conversation.
enum Picture {
    /// Nothing for a name we don't know.
    static func symbol(_ name: String) -> String? {
        switch name {
        case "model": "cpu"
        case "compact": "arrow.down.right.and.arrow.up.left"
        case "clear": "eraser"
        case "review": "checklist"
        case "resume": "clock.arrow.circlepath"
        case "new": "plus.square"
        case "save": "square.and.arrow.down"
        case "exit": "rectangle.portrait.and.arrow.right"
        case "search": "magnifyingglass"
        case "help": "questionmark.circle"
        case "plan": "map"
        case "run": "play"
        case "folder": "folder"
        case "file": "doc"
        case "copy": "doc.on.doc"
        case "paste": "doc.on.clipboard"
        case "undo": "arrow.uturn.backward"
        case "start": "play.circle"
        case "command": "terminal"
        case "edit": "pencil"
        case "stop": "stop"
        case "web": "globe"
        case "effort": "gauge.with.dots.needle.67percent"
        case "boost": "bolt"
        case "context": "chart.pie"
        case "usage": "chart.bar"
        case "permissions": "checkmark.shield"
        default: nil
        }
    }
}

extension View {
    /// The line that a fill command asks for. Only one view may ask at a time: a second box, behind an
    /// open list, closes the list and both boxes.
    func fillAlert(_ commands: Commands, when: Bool = true) -> some View {
        @Bindable var commands = commands
        return alert(
            commands.filling?.name ?? "",
            isPresented: Binding(
                get: { when && commands.filling != nil }, set: { if !$0 { commands.filling = nil } }),
            presenting: commands.filling
        ) { command in
            TextField(hint(command), text: $commands.fill)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            Button(command.name) {
                let value = commands.fill.trimmingCharacters(in: .whitespacesAndNewlines)
                commands.filling = nil
                if !value.isEmpty { commands.run(command, value: value) }
            }
            Button("Cancel", role: .cancel) { commands.filling = nil }
        }
    }

    private func hint(_ command: PaletteCommand) -> String {
        if case .fill(let hint) = command.does { hint } else { "" }
    }
}
