// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

/// A file the person attached, on its way to the machine or there.
struct PendingFile: Identifiable, Equatable {
    enum State: Equatable {
        case uploading(Double)
        case ready(Attachment)
        case failed(String)
    }
    let id = UUID()
    /// As it is named in the text: "photo.png".
    let name: String
    let local: URL
    var state: State
}

/// One session's conversation, as the core gives it.
@MainActor @Observable
final class ConversationStore {
    let ref: SessionRef
    private(set) var items: [Item] = []
    private(set) var older = false
    private(set) var sending: [Sending] = []
    private(set) var session: Session?
    private(set) var screen: ScreenText?
    private(set) var link: MachineLink = .connected
    private(set) var ended = false
    /// The first items have arrived, so an empty list really is empty.
    private(set) var loaded = false
    /// Goes up with every change at the end, so the screen can follow it.
    private(set) var changes = 0
    /// Where the person finds what came while they were away.
    private(set) var newSince: NewSince?
    /// Older rows come in, until the place where they stopped is here.
    @ObservationIgnored private var search: Task<Void, Never>?

    /// What the person is writing. It stays when they leave and come back.
    var draft = "" {
        didSet {
            if draft.isEmpty { secret = false } else if draft != oldValue, mayBeSecret { secret = true }
        }
    }
    /// Some of the draft was typed where it may be a password, so none of it goes to disk.
    @ObservationIgnored private var secret = false
    var files: [PendingFile] = []
    /// Photos that were picked and files that were pasted, which aren't in the bar yet.
    var coming: [UUID] = []
    /// Held messages that the person has answered and the computer hasn't yet: here, so that a row
    /// drawn again stays deaf.
    var answeringHeld: Set<String> = []
    /// Words typed while a command ran, which may have asked for a password: they aren't shown.
    private(set) var concealed: Set<String> = []
    /// All that agents said in long rows that were opened to their end, by the item, with the state
    /// of it that this is of.
    var said: [String: (rev: UInt64, all: String)] = [:]
    /// The number of what was in front when this draft was begun, for as long as there is a draft.
    @ObservationIgnored private var begunOver: UInt64?
    /// The app that this draft was begun for while it wasn't in front yet.
    @ObservationIgnored private var begunFor: String?

    @ObservationIgnored private let core: any CoreProtocol
    @ObservationIgnored private var handle: Conversation?
    /// The screens that show it. Two can for a moment: a screen that moved to the session of the one
    /// under it goes back, and the lower one is in front before the upper one has gone.
    @ObservationIgnored private var screens: Set<UUID> = []
    /// The last one that left. It can come back as it was.
    @ObservationIgnored private var left: UUID?
    /// When each row began, by its id, or 0 where nobody knows. Decided once: a line above a row must not come
    /// or go while somebody reads there.
    @ObservationIgnored private var began: [String: UInt64] = [:]
    /// The page stands at its end, so nobody reads near a line further up.
    @ObservationIgnored var standsAtEnd = false
    /// Somebody reads there.
    @ObservationIgnored private var read = false
    @ObservationIgnored private(set) var stopped: Stopped?
    /// Where they had stopped as they came back, and when that was. Nothing once that is dealt with.
    @ObservationIgnored private var back: (from: Stopped, at: Date)?
    @ObservationIgnored private var uploads: [UUID: TransferRelay] = [:]

    init(core: any CoreProtocol, ref: SessionRef, session: Session?) {
        self.core = core
        self.ref = ref
        self.session = session
    }

    func follow(for screen: UUID) {
        if screens.isEmpty {
            // A new page opens at the end, with nothing above it that somebody reads.
            if left != screen { newSince = nil }
            comesBack()
        }
        screens.insert(screen)
        follow()
    }

    /// True when no other screen shows it, and it isn't followed any more.
    @discardableResult func leave(_ screen: UUID) -> Bool {
        screens.remove(screen)
        guard screens.isEmpty else { return false }
        left = screen
        reads(false)
        search?.cancel()
        (search, back) = (nil, nil)
        stop()
        return true
    }

    // MARK: Where the person stopped

    /// Whether somebody reads the end of it. The page says so late if it has just gone.
    func reads(_ now: Bool) {
        if read, !now { stopsHere() }
        read = now && !screens.isEmpty
    }

    /// From here on what comes is new.
    private func stopsHere() {
        // They haven't got to where they had stopped: it isn't even here yet.
        guard search == nil else { return }
        // The rest of a text that is still being written is to come. A page that has nothing yet says nothing.
        guard let last = items.last(where: { $0.stands && !$0.isWriting }) else { return }
        let time = items.last { began($0) != nil }.flatMap(began)
        stopped = Stopped(place: last.place, began: time ?? 0, seen: .now)
    }

    /// The screen opens, or the app is in front again. Somebody who had scrolled up keeps the line that is there.
    func comesBack() {
        guard newSince == nil || standsAtEnd, let stopped else { return }
        search?.cancel()
        search = nil
        back = (stopped, .now)
        findNew()
    }

    func restore(_ stopped: Stopped) { self.stopped = stopped }

    /// Looks for the first row that came while the person was away. That can be a while after they are back, once
    /// the computer is reached.
    private func findNew() {
        guard let back else { return }
        // Together with the rows that it was looked for in: what comes in above a reader moves the page once.
        guard older, let first = items.first, first.place > back.from.place else { return putLine() }
        guard search == nil else { return }
        // All that is here is new, and so may be what is before it.
        search = Task {
            while older, let first = items.first?.place, first > back.from.place, !Task.isCancelled {
                await loadOlder()
                // The rows come a moment after the answer.
                for _ in 0..<20 where items.first?.place == first { try? await Task.sleep(for: .milliseconds(50)) }
                // No answer: then above the oldest row that is here.
                if items.first?.place == first { break }
            }
            guard !Task.isCancelled else { return }
            search = nil
            putLine()
        }
    }

    private func putLine() {
        guard let back else { return }
        let known = items.lastIndex { $0.place <= back.from.place }
        let first = items[(known.map { $0 + 1 } ?? 0)...].first { back.from.misses($0, began: began($0)) }
        // A run that is only told once it is over began before, and that says nothing here.
        guard let first else { return }
        let came = first.at.date
        self.back = nil
        // It came under the person's eyes, or they have scrolled up meanwhile and a line there stays.
        guard came <= back.at, newSince == nil || standsAtEnd else { return }
        // Seen before all of it had come from the computer, the end says less than its first new row.
        newSince = NewSince(place: first.place, seen: min(back.from.seen, came), from: back.from)
    }

    /// The person has seen the line.
    func foundNew() { newSince?.found = true }

    /// The person goes back to where they had stopped. They go on from there, also after they left, until they
    /// are at the end again.
    func goesBack() {
        foundNew()
        if let newSince { stopped = newSince.from }
        read = false
    }

    /// When a row began, where that is known.
    func began(_ item: Item) -> UInt64? {
        guard let began = began[item.id], began > 0 else { return nil }
        return began
    }

    /// No row may say a time that runs ahead of the rows below it.
    private func noteTimes(of new: [Item]) {
        // A message that waited has a new place once it is taken, and gets its time there.
        let new = new.filter { began[$0.id] == nil || $0.isSaid && $0.stands && began[$0.id] == 0 }
            .sorted { $0.place < $1.place }
        guard let first = new.first, let last = new.last else { return }
        // The time of a change says nothing about a row that others came after.
        var below = items.first { $0.place > last.place && began($0) != nil }.flatMap(began) ?? .max
        for item in new.reversed() {
            let own = item.stands ? item.began ?? 0 : 0
            began[item.id] = item.mayHaveChanged && own > below ? 0 : own
            if !item.mayHaveChanged, own > 0 { below = own }
        }
        // Two clocks at the edge of ten minutes are no step back. An old record that is read back is.
        var above = items.last { $0.place < first.place && began($0) != nil }.flatMap(began) ?? 0
        for item in new {
            guard let own = began(item) else { continue }
            if own < above, above - own < 600_000 { began[item.id] = above } else { above = own }
        }
    }

    /// Only while a screen shows it: the machine takes a followed conversation as somebody looking,
    /// and sends no push. What arrived stays, to be shown at once next time.
    private func follow() {
        guard handle == nil else { return }
        handle = core.watchConversation(
            machine: ref.machine, session: ref.session,
            listener: ConversationRelay { [weak self] event in self?.take(event) })
    }

    func stop() {
        handle?.stop()
        handle = nil
        // A program that leaves while nobody looks says nothing. Its screen is sent again if it stayed.
        screen = nil
    }

    private func take(_ event: ConversationEvent) {
        switch event {
        case .items(let new, let fresh, let older):
            let end = items.last
            noteTimes(of: new)
            merge(new, fresh: fresh)
            self.older = older
            findNew()
            loaded = true
            // A page of older messages changes nothing at the end.
            if fresh || items.last != end { changes += 1 }
        case .sending(let list):
            let grew = list.count > sending.count
            sending = list
            if grew { changes += 1 }
        case .session(let session):
            self.session = session
            if session.password != nil, !draft.isEmpty { secret = true }
        case .screen(let screen): self.screen = screen
        case .link(let link): self.link = link
        case .ended: ended = true
        }
    }

    /// Items are replaced by id and kept in the order of their place.
    private func merge(_ new: [Item], fresh: Bool) {
        if fresh {
            items = new.sorted { $0.place < $1.place }
            return
        }
        var list = items
        var index = Dictionary(list.enumerated().map { ($1.id, $0) }, uniquingKeysWith: { $1 })
        var unsorted = false
        for item in new {
            if let i = index[item.id] {
                unsorted = unsorted || list[i].place != item.place
                list[i] = item
            } else {
                unsorted = unsorted || (list.last.map { $0.place > item.place } ?? false)
                index[item.id] = list.count
                list.append(item)
            }
        }
        if unsorted { list.sort { $0.place < $1.place } }
        items = list
    }

    func loadOlder() async {
        guard older else { return }
        await handle?.older()
    }

    func output(of item: String) async throws -> String {
        guard let handle else { return "" }
        return try await handle.output(item: item)
    }

    func seen() { handle?.seen() }
    func retry(_ id: String) {
        guard let front = session?.front else { return }
        handle?.retry(sending: id, front: front)
    }
    func cancel(_ id: String) { handle?.cancel(sending: id) }

    // MARK: Attachments

    /// Starts bringing a file to the machine. The name is made unique among the attached ones.
    func attach(_ local: URL, name wanted: String) {
        var name = wanted.replacingOccurrences(of: "[", with: "(").replacingOccurrences(of: "]", with: ")")
        let stem = (name as NSString).deletingPathExtension
        let ext = (name as NSString).pathExtension
        var n = 2
        while files.contains(where: { $0.name == name }) {
            name = ext.isEmpty ? "\(stem) \(n)" : "\(stem) \(n).\(ext)"
            n += 1
        }
        let file = PendingFile(name: name, local: local, state: .uploading(0))
        files.append(file)
        upload(file.id)
    }

    func upload(_ id: UUID) {
        guard let file = files.first(where: { $0.id == id }) else { return }
        set(id, .uploading(0))
        let relay = TransferRelay { [weak self] fraction in
            guard let self, case .uploading = self.files.first(where: { $0.id == id })?.state else { return }
            self.set(id, .uploading(fraction))
        }
        uploads[id] = relay
        Task {
            do {
                let attachment = try await core.upload(
                    machine: ref.machine, session: ref.session, path: file.local.path, name: file.name,
                    progress: relay)
                set(id, .ready(attachment))
                Attach.discard(file.local)
            } catch {
                set(id, .failed(Trouble.words(error)))
            }
            uploads[id] = nil
        }
    }

    func remove(_ id: UUID) {
        uploads[id]?.stop()
        uploads[id] = nil
        guard let file = files.first(where: { $0.id == id }) else { return }
        draft = draft.replacingOccurrences(of: "[\(file.name)]", with: "")
        files.removeAll { $0.id == id }
        Attach.discard(file.local)
    }

    private func set(_ id: UUID, _ state: PendingFile.State) {
        guard let i = files.firstIndex(where: { $0.id == id }) else { return }
        files[i].state = state
    }

    var uploading: Bool {
        files.contains { if case .uploading = $0.state { true } else { false } }
    }

    // MARK: Saying

    var canSend: Bool {
        !uploading && coming.isEmpty && !namesFailed && (!typed(in: session).isEmpty || files.contains { goes($0, to: session) })
    }

    /// Text that names a file which didn't get there waits for it, or for its name to go.
    private var namesFailed: Bool {
        files.contains { file in
            if case .failed = file.state { draft.contains("[\(file.name)]") } else { false }
        }
    }

    /// The computer says whether a file that the text doesn't name gets there. Where it doesn't, the file
    /// would be lost, so it stays in the bar.
    private func takesUnnamed(_ session: Session?) -> Bool { session?.takesFiles == true }

    private func goes(_ file: PendingFile, to session: Session?) -> Bool {
        guard case .ready = file.state else { return false }
        return takesUnnamed(session) || draft.contains("[\(file.name)]")
    }

    /// An editor takes the text as it is, also the space at its start and the new lines at its end.
    private func typed(in session: Session?) -> String {
        session?.kind == .screen ? draft : draft.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// What is typed now may be a password: an agent and a shell at its prompt ask for none here, and
    /// whatever else is in front may. An `ssh` session's own questions can't be seen from outside.
    private var mayBeSecret: Bool {
        guard let session, !session.isAgent else { return false }
        switch session.state {
        case .working, .needsYou: return true
        default: return session.app != "shell"
        }
    }

    /// What is in the bar and not sent, to be kept over the app being ended.
    var kept: Kept.Message? {
        guard !secret, !draft.isEmpty || !files.isEmpty || !coming.isEmpty else { return nil }
        // A photo that was still coming has no name yet, and counts all the same.
        let attached = files.map(\.name) + coming.map(\.uuidString)
        return Kept.Message(text: draft, begunOver: begunOver, begunFor: begunFor, files: attached)
    }

    func restore(_ message: Kept.Message) {
        // As it was written, names of files and all: a command without them is another command.
        draft = message.text
        secret = false
        (begunOver, begunFor) = (message.begunOver, message.begunFor)
    }

    /// Notes what a draft is written over. While an app that was started isn't in front yet, the draft
    /// is for that app and nothing is noted.
    func noteDraft(over screen: Session?, awaiting: String?) {
        // A file that waits in the bar for its name pins no program.
        if draft.isEmpty, files.isEmpty || !takesUnnamed(screen) {
            (begunOver, begunFor) = (nil, nil)
        } else if begunOver == nil, let screen, awaiting == nil || screen.isAgent {
            begunOver = screen.front
        } else if begunOver == nil {
            begunFor = awaiting
        }
    }

    /// Clears the bar at once; the core shows the message as on its way. It goes to the program it was
    /// written over. If that one has left, the computer says so, and "Send again" is then a choice made
    /// seeing what is there now.
    ///
    /// Words for an app that never came don't go to the shell, which would run them: the first tap
    /// says so and sends nothing.
    func send(when: When, to screen: Session?) -> String? {
        guard canSend, let screen else { return nil }
        if let app = begunFor, screen.kind == .shell {
            (begunOver, begunFor) = (nil, nil)
            return "\(app) isn't running, so nothing was sent. Send again to type this in Terminal."
        }
        let gone = Set(files.filter { goes($0, to: screen) }.map(\.id))
        let attached = files.compactMap { file -> Attachment? in
            if gone.contains(file.id), case .ready(let attachment) = file.state { return attachment }
            return nil
        }
        let text = typed(in: screen)
        // Another program came to the front with the tap, and it takes no file that the text doesn't name.
        guard !text.isEmpty || !attached.isEmpty else { return nil }
        // What comes now is the answer to it.
        back = nil
        let front = begunOver ?? screen.front
        (begunOver, begunFor) = (nil, nil)
        if !screen.isAgent, case .working = screen.state { concealed.insert(text) }
        draft = ""
        files.removeAll { gone.contains($0.id) }
        core.say(machine: ref.machine, session: ref.session, front: front, text: text, files: attached, when: when)
        return nil
    }
}
