// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The fake core's state, which changes as a real one would when the person does something.

#if DEBUG
import UIKit

@MainActor
final class FakeWorld {
    private(set) var cards: [MachineCard]
    var listener: (any MachinesListener)? {
        didSet { publish() }
    }
    /// What the "slow" link still has to carry.
    private(set) var unconfirmed: [Unconfirmed] = []
    private let scenario: String
    /// The question of "asks-over" or "two-questions-late" is on its way.
    private var asksOver = false
    private var conversations: [String: any ConversationListener] = [:]
    private var items: [String: [Item]] = [:]
    /// The last message of each conversation that failed.
    private var refused: [String: Sending] = [:]
    private var pinned: [String] = []
    private var hidden: Set<String> = []
    private var screen = FakeData.screen
    /// Whether the phone is told when an agent has finished.
    var whenDone = true
    private(set) var phones = [
        Phone(id: "this", name: "This iPhone", paired: FakeData.ago(86_400 * 3), seen: nil, here: true, this: true),
        Phone(id: "ipad", name: "Riley's iPad", paired: FakeData.ago(86_400 * 40),
              seen: FakeData.ago(7200), here: false, this: false),
    ]

    init(_ scenario: String) {
        self.scenario = scenario
        cards = FakeData.scenario(scenario)
        if scenario == "account" { account = FakeData.account }
        if scenario == "new-phone" { account = FakeData.asked }
        // The computer that is offered turns out to have this phone already.
        if scenario == "added-late" {
            account = FakeData.account
            after(30_000) { self.account.devices[0].here = true }
        }
        if scenario == "took-off" { account = FakeData.tookOff }
        if scenario == "told" { account = FakeData.told }
        // The computer of the question on the sheet goes away and comes back.
        if scenario == "two-questions-away" {
            after(20_000) {
                self.cards[0].link = .away(since: FakeData.ago(0))
                self.publish()
            }
            after(32_000) {
                self.cards[0].link = .connected
                self.publish()
            }
        }
        // Somebody else answers while an answer is written here: a while after its first letter, however long it
        // took to get there.
        if scenario == "question-goes" {
            Task {
                let typed = NotificationCenter.default.notifications(named: UITextView.textDidChangeNotification)
                for await _ in typed.map({ _ in true }) { break }
                after(15_000) {
                    if let ask = self.cards[0].asks.first { self.finish(0, ask, by: "Riley's iPad", reply: "Both") }
                }
            }
        }
        // The numbers on a page change while it is read.
        if scenario == "opened-page" {
            after(40_000) {
                guard self.cards[0].asks.first?.page?.seen == 1 else { return }
                self.cards[0].asks[0].what = FakeData.page("Usage", used: 39, seen: 2)
                self.publish()
            }
        }
        // Another dialog takes the first one's place, perhaps under a finger.
        if scenario == "dialog-moves" {
            after(10_000) {
                self.cards[0].asks[0].what = .inTerminal(
                    text: "Claude Code asks before it deletes",
                    rows: ["Delete all build output?", "", "❯ 1. Delete it", "  2. Keep it"],
                    keys: ["1", "2", "up", "down", "enter", "esc"], seen: 2)
                self.publish()
            }
        }
    }

    // MARK: The account

    private(set) var account = AccountCard(email: nil, devices: [], waiting: []) {
        didSet { accountListener?.account(account: account) }
    }
    var accountListener: (any AccountListener)? {
        didSet { accountListener?.account(account: account) }
    }

    func signIn(_ email: String, _ code: String, alone: Bool = false) throws -> AccountCard {
        if code != "123456" { throw Trouble.BadCode(text: "That isn't the code. Try again.") }
        if email.hasPrefix("full@"), !alone { throw Trouble.Full(text: "This account is full.") }
        var signed = FakeData.account
        signed.email = email
        account = signed
        return signed
    }

    func signOut() { account = AccountCard(email: nil, devices: [], waiting: []) }

    func dismissWarning() { account.warning = nil }

    func hideWaiting(_ line: Waiting) { account.waiting.removeAll { $0 == line } }

    func letInAnswered() {
        account.letIn = nil
    }

    func removeDevice(_ id: String) {
        // The demo's computer is off.
        if let phone = account.devices.first(where: { $0.id == id && !$0.computer }) {
            account.waiting += phone.getsInto.map { Waiting(phone: phone.name, computer: $0, how: .off) }
        }
        account.devices.removeAll { $0.id == id }
    }

    func compare(_ device: String?, _ listener: any JoinListener) -> Joining {
        let joining = FakeJoining(noHandle: .init())
        joining.listener = listener
        joining.computer = account.devices.contains { $0.id == device && $0.computer }
        let name = account.devices.first { $0.id == device }?.name ?? "Riley's iPad"
        listener.step(step: .connecting)
        // This phone waits: it shows the number, and a moment later the other phone has tapped it.
        guard device != nil else {
            after(700) { joining.listener?.step(step: .show(number: "408 113")) }
            after(2500) { [weak self] in
                guard let listener = joining.listener else { return }
                self?.account.letIn = "Riley's iPad"
                listener.step(step: .done(name: "Riley's iPad"))
            }
            return joining
        }
        let three = ["408 113", "271 828", "930 562"]
        let numbers = joining.computer ? three : three + ["117 394", "605 248", "852 076"]
        after(700) {
            joining.listener?.step(step: .pick(numbers: numbers))
        }
        joining.done = { [weak self] in
            if let index = self?.account.devices.firstIndex(where: { $0.id == device }) {
                self?.account.devices[index].here = true
            }
            if joining.computer { self?.addMachine(name) }
            joining.listener?.step(step: .done(name: name))
        }
        return joining
    }

    private func addMachine(_ name: String) {
        cards.append(MachineCard(
            machine: FakeData.machine("new", name), link: .connected, sessions: [], asks: [], apps: FakeData.apps))
        publish()
    }

    private var dropped: Date?

    /// In "link-drops" the computer goes while a terminal is open. A key that comes after that shows
    /// in the machine's name, where a test can read it.
    func dropLink() {
        cards[0].link = .connecting(since: FakeData.ago(0))
        dropped = .now
        publish()
    }

    /// In "full-screen" everything that reaches the program shows there.
    func typedIntoTerminal(_ bytes: Data) {
        if scenario == "full-screen" {
            cards[0].machine.name = "got " + String(decoding: bytes, as: UTF8.self).filter { $0 != "\u{1B}" }
            return publish()
        }
        // The app hears of the drop a moment later, so a key right after it is not counted.
        guard scenario == "link-drops", let dropped, Date.now.timeIntervalSince(dropped) > 0.5 else { return }
        cards[0].machine.name = "typed while away"
        publish()
    }

    /// The card as its computer sends it, with what each session offers at this moment and what it did last.
    private func sent(_ card: MachineCard) -> MachineCard {
        var sent = card
        for i in card.sessions.indices {
            let session = card.sessions[i]
            let items = items["\(card.machine.id)/\(session.id)"] ?? FakeData.items(session.id, scenario: scenario)
            sent.sessions[i].commands = FakeData.commands(session, on: card, scenario: scenario)
            sent.sessions[i].detail = FakeData.detail(session, items)
        }
        return sent
    }

    private func publish() {
        listener?.machines(machines: cards.map(sent))
        for (key, conversation) in conversations {
            let parts = key.split(separator: "/").map(String.init)
            if let session = session(parts[0], parts[1]) {
                conversation.session(session: session)
            } else {
                conversation.ended()
                conversations[key] = nil
            }
        }
    }

    private func card(_ machine: String) -> Int? { cards.firstIndex { $0.machine.id == machine } }

    private func session(_ machine: String, _ id: String) -> Session? {
        card(machine).flatMap { sent(cards[$0]).sessions.first { $0.id == id } }
    }

    private func change(_ machine: String, _ id: String, _ edit: (inout Session) -> Void) {
        guard let c = card(machine), let s = cards[c].sessions.firstIndex(where: { $0.id == id }) else { return }
        edit(&cards[c].sessions[s])
        publish()
    }

    private func after(_ milliseconds: Int, _ work: @escaping @MainActor () -> Void) {
        Task {
            try? await Task.sleep(for: .milliseconds(milliseconds))
            work()
        }
    }

    // MARK: Machines

    func seen(app: String, on machine: String) {
        guard let c = card(machine), let a = cards[c].apps.firstIndex(where: { $0.id == app }) else { return }
        cards[c].apps[a].new = false
        publish()
    }

    func pair(_ code: String, _ listener: any PairListener) async throws -> String {
        for step in [PairStep.looking, .connecting, .checking] {
            listener.step(step: step)
            try await Task.sleep(for: .milliseconds(500))
        }
        if code.hasSuffix("wrong") || code.hasSuffix("ZZZZ") {
            throw Trouble.BadCode(text: "That code isn't right. Check it on your computer and try again.")
        }
        let new = FakeData.machine("new", "Riley's Mac mini")
        var card = MachineCard(machine: new, link: .connected, sessions: [], asks: [], apps: FakeData.apps)
        if scenario == "first-ask" { (card.sessions, card.asks) = (FakeData.demo()[0].sessions, [FakeData.migration]) }
        if scenario == "broken" {
            after(1_500) {
                self.cards.append(card)
                self.publish()
            }
            throw Trouble.NoAnswer(text: "The connection broke. Check your computer list.")
        }
        cards.append(card)
        listener.step(step: .done(machine: "new", name: new.name))
        publish()
        return "new"
    }

    func removeMachine(_ machine: String) {
        cards.removeAll { $0.machine.id == machine }
        publish()
    }

    func rename(_ machine: String, _ name: String) {
        guard let c = card(machine) else { return }
        cards[c].machine.name = name
        publish()
    }

    func settings(_ machine: String, _ settings: MachineSettings) {
        guard let c = card(machine) else { return }
        cards[c].machine.settings = settings
        publish()
    }

    func removePhone(_ id: String) { phones.removeAll { $0.id == id } }

    // MARK: Sessions

    func start(_ machine: String, _ app: String?, _ folder: String?) async throws -> String {
        try await Task.sleep(for: .milliseconds(400))
        guard let c = card(machine) else { throw Trouble.NoAnswer(text: "That computer isn't answering.") }
        if folder == cards[c].machine.home + "/no/such" {
            throw Trouble.Refused(why: .gone, text: "That folder isn't there.")
        }
        let id = "new-\(cards[c].sessions.count)"
        let installed = cards[c].apps.first { $0.id == app }
        cards[c].sessions.insert(
            FakeData.session(
                id, installed?.name ?? "", app: app ?? "shell",
                folder: folder ?? cards[c].machine.home, state: .idle,
                kind: installed?.agent == true ? .agent : app == "nano" ? .screen : .shell),
            at: 0)
        publish()
        return id
    }

    func close(_ machine: String, _ session: String) {
        guard let c = card(machine) else { return }
        cards[c].sessions.removeAll { $0.id == session }
        cards[c].asks.removeAll { $0.session == session }
        publish()
    }

    func unwatch(_ machine: String, _ session: String, _ listener: any ConversationListener) {
        let key = "\(machine)/\(session)"
        if conversations[key] === listener { conversations[key] = nil }
        if !gone, scenario.hasPrefix("back-"), items[key]?.last?.id == "item-56" {
            gone = true
            items[key]? += FakeData.sinceThen(FakeData.rows(scenario))
        }
    }

    /// The person was away once.
    private var gone = false
    private var started = false

    /// The app is in front again, or the Terminal is. What comes meanwhile takes a moment to get here.
    func reached() {
        guard started else { return started = true }
        guard !gone, scenario.hasPrefix("back-"), let key = conversations.keys.first else { return }
        gone = true
        after(700) { [self] in
            let new = FakeData.sinceThen(FakeData.rows(scenario))
            items[key]? += new
            conversations[key]?.items(items: new, fresh: false, older: false)
        }
    }

    func watch(_ machine: String, _ session: String, _ listener: any ConversationListener) {
        let key = "\(machine)/\(session)"
        conversations[key] = listener
        // A question comes while the person does something in the first session that was opened.
        if scenario.hasPrefix("asks-over"), !asksOver {
            asksOver = true
            var ask = scenario == "asks-over-choice" ? FakeData.one : FakeData.migration
            ask.session = "claude"
            var asks = [ask]
            if scenario == "asks-over-two" {
                asks.append(FakeData.release)
                asks[1].session = "codex"
            }
            after(20_000) { [asks] in
                self.cards[0].asks = asks
                self.publish()
            }
        }
        // Its `kr` has just started: an ask of before comes back some seconds after the first list, and under
        // another name, because a phone takes for over what that list doesn't have.
        if scenario == "two-questions-late", session == "claude", !asksOver {
            asksOver = true
            after(2_000) { self.publish() }
            after(7_000) {
                var again = FakeData.migration
                again.id = "ask-migrate-again"
                self.cards[0].asks.append(again)
                self.publish()
            }
        }
        if items[key] == nil { items[key] = FakeData.items(session, scenario: scenario) }
        after(120) { [self] in
            guard let now = self.session(machine, session), let c = card(machine) else { return }
            listener.session(session: now)
            listener.link(link: cards[c].link)
            let all = items[key] ?? []
            // A phone has the last rows of a long conversation, and the computer the rest.
            let here = scenario == "long-way" ? all.suffix(100) : scenario.hasPrefix("since-") ? all.suffix(40) : all[...]
            first[key] = here.first?.place
            listener.items(items: Array(here), fresh: true, older: here.count < all.count)
            if now.app == "nano" { listener.screen(screen: screen) }
        }
    }

    /// The first row that the phone has of a conversation.
    private var first: [String: UInt64] = [:]

    func older(_ machine: String, _ session: String) async {
        let key = "\(machine)/\(session)"
        let before = (items[key] ?? []).filter { $0.place < first[key] ?? 0 }
        // The last ones come late, when somebody reads near them and the finger is off: a page that they move
        // shows it. In two scenarios the agent goes on meanwhile, and right after.
        let late = scenario.hasPrefix("since-late")
        let goesOn = scenario == "long-way" || late
        let wait = late ? 12_000 : before.count > 60 && !goesOn ? 50 : 2_000
        if goesOn {
            after(wait * 3 / 4) { [self] in
                add(machine, session, .wrote(text: "Said while the older rows are on their way.", writing: false))
            }
        }
        try? await Task.sleep(for: .milliseconds(wait))
        guard let page = before.suffix(60).first else { return }
        first[key] = page.place
        conversations[key]?.items(items: before.suffix(60), fresh: false, older: before.count > 60)
        guard goesOn else { return }
        // At once, and longer than the rows that came: the page grows above and at its end in one go.
        add(machine, session, .wrote(
            text: "Said right as they came. " + String(repeating: "It goes on for a while. ", count: 8), writing: false))
    }

    private func add(_ machine: String, _ session: String, _ what: What, in minutes: UInt64 = 0) {
        let key = "\(machine)/\(session)"
        let n = (items[key]?.map(\.place).max() ?? 0) + 1
        let item = Item(id: "item-\(n)", rev: 1, place: n, at: Date.now.millis + minutes * 60_000, what: what)
        items[key, default: []].append(item)
        let older = first[key] ?? 0 > items[key]?.first?.place ?? 0
        conversations[key]?.items(items: [item], fresh: false, older: older)
    }

    /// A long answer that grows as one item, as an agent's does, also while nobody looks.
    private func count(_ machine: String, _ session: String, _ asked: String) {
        let key = "\(machine)/\(session)"
        add(machine, session, .said(text: asked, files: [], queued: false))
        let place = (items[key]?.map(\.place).max() ?? 0) + 1
        Task {
            for n in 1...100 {
                let item = Item(
                    id: "count", rev: UInt64(n), place: place, at: Date.now.millis,
                    what: .wrote(text: FakeData.count(n).replacingOccurrences(of: "number", with: "new number"), writing: n < 100))
                items[key]?.removeAll { $0.id == item.id }
                items[key, default: []].append(item)
                conversations[key]?.items(items: [item], fresh: false, older: false)
                try? await Task.sleep(for: .milliseconds(200))
            }
        }
    }

    func sayAgain(_ machine: String, _ session: String) {
        let key = "\(machine)/\(session)"
        guard var again = refused.removeValue(forKey: key) else { return }
        (again.failed, again.after) = (nil, nil)
        conversations[key]?.sending(sending: [again])
        after(500) { [self] in say(machine, session, again.text, again.files, .queue) }
    }

    func say(_ machine: String, _ session: String, _ text: String, _ files: [Attachment], _ when: When) {
        let key = "\(machine)/\(session)"
        if scenario == "long-talk" {
            if text.hasPrefix("Count") { return count(machine, session, text) }
            add(machine, session, .said(text: text, files: [], queued: false))
            return after(700) { [self] in add(machine, session, .wrote(text: "Done: \(text).", writing: false)) }
        }
        // One that ran half an hour ago changes once more, with the time of now.
        if scenario.hasPrefix("back-"), var run = items[key]?.first(where: { $0.id == "item-59" }) {
            run.at = Date.now.millis
            put(key, run)
        }
        let failed: Failure? = scenario == "errors" || scenario == "left" || text.hasPrefix("refuse")
            ? Failure(why: .other, text: "Studio Mac didn't answer. It is kept here.") : nil
        let sending = Sending(
            id: failed == nil ? "sending" : "failed", text: text, files: files, failed: failed, waiting: false,
            again: scenario != "left", after: failed == nil ? nil : items[key]?.map(\.place).max() ?? 0)
        if failed != nil { refused[key] = sending }
        conversations[key]?.sending(sending: failed == nil ? [refused[key], sending].compactMap(\.self) : [sending])
        if scenario == "slow" {
            return unconfirmed.append(Unconfirmed(id: "sending", machine: machine, session: session, sent: false, failed: nil))
        }
        guard failed == nil else { return }
        after(600) { [self] in
            conversations[key]?.sending(sending: [refused[key]].compactMap(\.self))
            let shell = self.session(machine, session)?.kind == .shell
            // The question of another session comes while the person does something else here.
            if scenario == "asks-later" {
                after(6_000) {
                    var ask = FakeData.migration
                    ask.id = "later \(text) \(Date.now.millis)"
                    self.cards[0].asks = [ask]
                    self.publish()
                }
            }
            if shell {
                add(machine, session, .ran(
                    title: text, detail: "", state: .good, output: "\(text): done\n", more: false, exit: 0,
                    took: 40, folder: nil))
                return
            }
            let asked = card(machine).map { cards[$0].asks.contains { $0.session == session && $0.page == nil } }
            add(machine, session, .said(text: text, files: files.map(\.file), queued: asked == true, held: false))
            if asked == true { return }
            change(machine, session) {
                $0.state = .working(since: Date.now.millis)
                $0.canQueue = true
            }
            if scenario.hasPrefix("stream") { return stream(machine, session, words: 0) }
            after(2500) { [self] in
                add(machine, session, .wrote(text: "Done. Tell me if you want it another way.", writing: false))
                change(machine, session) {
                    $0.state = .finished(at: Date.now.millis, failed: false)
                    $0.canQueue = false
                }
            }
        }
    }

    /// A reply that arrives as fast as Claude Code's does, about a hundred words a second. In the
    /// pause scenario it stops after one line, so that a test can act while nothing moves.
    private func stream(_ machine: String, _ session: String, words: Int) {
        let pause = scenario == "stream-pause"
        let all = String(repeating: "The totals are kept in one place now, and every page reads them from there. ",
                         count: pause ? 400 : 150).split(separator: " ")
        let key = "\(machine)/\(session)"
        after(pause && words == 16 ? 15_000 : 150) { [self] in
            let done = words + 16 >= all.count
            let what = What.wrote(text: all.prefix(words + 16).joined(separator: " "), writing: !done)
            if words == 0 {
                // So much later that it has a time line of its own.
                add(machine, session, what, in: scenario == "stream" ? 0 : 10)
            } else if var item = items[key]?.last, let count = items[key]?.count {
                item.rev += 1
                item.what = what
                items[key]?[count - 1] = item
                conversations[key]?.items(items: [item], fresh: false, older: false)
            }
            if !done {
                stream(machine, session, words: words + 16)
            } else {
                change(machine, session) { $0.state = .finished(at: Date.now.millis, failed: false) }
            }
        }
    }

    func press(_ machine: String, _ session: String, _ keys: [String]) {
        guard keys == ["esc"] || keys == ["ctrl+c"] else { return }
        add(machine, session, .note(text: "Stopped", bad: false))
        change(machine, session) {
            $0.state = .idle
            $0.canQueue = false
        }
    }

    func cursor(_ session: String, _ row: UInt32, _ col: UInt32) {
        let row = min(Int(row), screen.rows.count - 1)
        screen.cursor = Spot(row: UInt32(max(0, row)), col: col)
        for (key, conversation) in conversations where key.hasSuffix("/\(session)") {
            conversation.screen(screen: screen)
        }
    }

    func run(_ machine: String, _ session: String, _ command: String, _ value: String?) async throws {
        if scenario == "late" { try await Task.sleep(for: .seconds(14)) }
        if scenario == "errors" {
            try await Task.sleep(for: .seconds(2))
            let name = card(machine).map { cards[$0].machine.name } ?? "The computer"
            throw Trouble.NoAnswer(text: "\(name) didn't answer. Try again.")
        }
        if command.hasPrefix("start/") {
            let id = String(command.dropFirst(6))
            let app = card(machine).flatMap { cards[$0].apps.first { $0.id == id } }
            guard let app, app.agent || id == "nano" else {
                // The shell runs it, and has its prompt back.
                let line = [id, value].compactMap(\.self).joined(separator: " ")
                return add(machine, session, .ran(
                    title: line, detail: "", state: .good, output: "", more: false, exit: 0, took: 300, folder: nil))
            }
            change(machine, session) {
                $0 = FakeData.session(
                    session, app.name, app: id, folder: $0.folder, state: .idle, kind: app.agent ? .agent : .screen)
            }
            return
        }
        if command.hasPrefix("held/"), let value {
            try await unhold(machine, session, value, send: command == "held/send")
            return
        }
        if command.hasSuffix("/stop") { return press(machine, session, ["ctrl+c"]) }
        add(machine, session, .note(text: "\(command)\(value.map { " \($0)" } ?? "")", bad: false))
    }

    /// As the computer does it: a sent one waits for its turn and then stands where it went in, and
    /// one written in a conversation that the agent has left isn't sent.
    private func unhold(_ machine: String, _ session: String, _ id: String, send: Bool) async throws {
        try await Task.sleep(for: .milliseconds(500))
        let key = "\(machine)/\(session)"
        guard var item = items[key]?.first(where: { $0.id == id }),
              case .said(let text, let files, _, true) = item.what
        else { throw Trouble.Refused(why: .other, text: "That message isn't waiting any more.") }
        if send, text == "Then tag the release." {
            let why = "That message was written in another conversation, so it wasn't sent."
            throw Trouble.Refused(why: .other, text: why)
        }
        item.what = send ? .said(text: text, files: files, queued: true, held: false)
            : .note(text: "A queued message was deleted.", bad: false)
        put(key, item)
        guard send else { return }
        Task {
            try? await Task.sleep(for: .seconds(2))
            item.what = .said(text: text, files: files, queued: false, held: false)
            item.place = (items[key]?.map(\.place).max() ?? 0) + 1
            put(key, item)
        }
    }

    private func put(_ key: String, _ item: Item) {
        guard let at = items[key]?.firstIndex(where: { $0.id == item.id }) else { return }
        var item = item
        item.rev = (items[key]?[at].rev ?? 0) + 1
        items[key]?[at] = item
        conversations[key]?.items(items: [item], fresh: false, older: false)
    }

    func answer(_ machine: String, _ ask: String, _ answer: Answer) async throws {
        // A link so slow that the core gives up.
        if scenario == "slow" {
            try await Task.sleep(for: .seconds(20))
            throw Trouble.NoAnswer(text: "\(cards[card(machine) ?? 0].machine.name) didn't answer. Check before you try again.")
        }
        try await Task.sleep(for: .milliseconds(500))
        guard let c = card(machine), let open = cards[c].asks.first(where: { $0.id == ask }) else {
            throw Trouble.Refused(why: .alreadyAnswered, text: "It was answered already.")
        }
        if scenario == "faster" {
            finish(c, open, by: "Riley's iPad", reply: "Denied")
            throw Trouble.Refused(why: .alreadyAnswered, text: "Riley's iPad already answered: Denied.")
        }
        if scenario == "errors" {
            throw Trouble.NoAnswer(text: "\(cards[c].machine.name) didn't answer. Try again.")
        }
        if case .key(let key, _) = answer, let page = open.page,
           let i = cards[c].asks.firstIndex(where: { $0.id == ask }) {
            if key == "esc" {
                cards[c].asks.remove(at: i)
            } else {
                cards[c].asks[i].what = FakeData.page(
                    key == "right" ? "Status" : "Usage", further: key == "pagedown", seen: page.seen + 1)
            }
            return publish()
        }
        if case .key(let key, let seen) = answer {
            guard case .inTerminal(let text, var rows, let keys, seen, _) = open.what else {
                throw Trouble.Refused(why: .other, text: "The screen changed. Look again.")
            }
            // The arrows move the mark to the other choice. Any other key answers.
            if key == "up" || key == "down",
               let from = rows.firstIndex(where: { $0.hasPrefix("❯ ") }),
               let to = rows.firstIndex(where: { $0.hasPrefix("  ") }),
               let i = cards[c].asks.firstIndex(where: { $0.id == ask }) {
                rows[from] = "  " + rows[from].dropFirst(2)
                rows[to] = "❯ " + rows[to].dropFirst(2)
                cards[c].asks[i].what = .inTerminal(text: text, rows: rows, keys: keys, seen: seen + 1)
                publish()
                return
            }
        }
        let reply: String = switch answer {
        case .allow: "Allowed"
        case .deny: "Denied"
        default: "Sent"
        }
        finish(c, open, by: "This iPhone", reply: reply)
    }

    private func finish(_ c: Int, _ ask: Ask, by: String, reply: String) {
        let machine = cards[c].machine.id
        cards[c].asks.removeAll { $0.id == ask.id }
        listener?.askOver(machine: machine, ask: ask.id, over: .answered(by: by, reply: reply))
        if case .permission(let title, let detail, _, _, _, _) = ask.what {
            add(machine, ask.session, .asked(ask: ask.id, title: title, detail: detail, reply: reply))
        }
        change(machine, ask.session) {
            $0.state = .working(since: Date.now.millis)
            $0.line = "Running the tests"
            $0.canQueue = true
        }
        publish()
        // What was written meanwhile goes once the turn is done.
        let key = "\(machine)/\(ask.session)"
        after(4_000) { [self] in
            for var item in items[key] ?? [] {
                guard case .said(let text, let files, true, false) = item.what else { continue }
                item.what = .said(text: text, files: files, queued: false, held: false)
                put(key, item)
            }
        }
    }

    // MARK: Palette

    func palette(_ machine: String, _ session: String) -> [PaletteEntry] {
        let commands = self.session(machine, session)?.commands ?? []
        let entries = commands.map {
            PaletteEntry(
                command: $0, pinned: pinned.contains($0.id), hidden: hidden.contains($0.id),
                row: !($0.isAlias || $0.id.contains("/skill/")) || $0.start || pinned.contains($0.id))
        }
        let first = pinned.compactMap { id in entries.first { $0.command.id == id && !$0.hidden } }
        let rest = entries.filter { !$0.pinned && !$0.hidden }
        return first + rest.filter(\.row) + rest.filter { !$0.row } + entries.filter(\.hidden)
    }

    func pin(_ command: String, _ on: Bool) {
        pinned.removeAll { $0 == command }
        if on { pinned.append(command) }
    }

    func movePin(_ command: String, _ to: Int) {
        guard let i = pinned.firstIndex(of: command) else { return }
        pinned.remove(at: i)
        pinned.insert(command, at: min(to, pinned.count))
    }

    func hide(_ command: String, _ on: Bool) {
        if on {
            hidden.insert(command)
            pinned.removeAll { $0 == command }
        } else {
            hidden.remove(command)
        }
    }

    // MARK: Files

    /// Writes a sample file where a download would put it.
    func sample(_ path: String) -> String {
        let name = (path as NSString).lastPathComponent
        let url = Attach.place(name)
        if name.hasSuffix(".png") {
            let size = CGSize(width: 900, height: 500)
            let image = UIGraphicsImageRenderer(size: size).image { context in
                UIColor(red: 0.89, green: 0.93, blue: 0.91, alpha: 1).setFill()
                context.fill(CGRect(origin: .zero, size: size))
                for (i, label) in ["Cart", "Code", "Total"].enumerated() {
                    let box = CGRect(x: 60 + i * 280, y: 180, width: 220, height: 140)
                    UIColor.white.setFill()
                    UIBezierPath(roundedRect: box, cornerRadius: 24).fill()
                    (label as NSString).draw(
                        at: CGPoint(x: box.minX + 60, y: box.minY + 48),
                        withAttributes: [.font: UIFont.boldSystemFont(ofSize: 40), .foregroundColor: UIColor.darkGray])
                }
            }
            try? image.pngData()?.write(to: url)
        } else if name.hasSuffix(".html") {
            var page = "<meta name=viewport content='width=device-width'><h1>Tides</h1><p>From \(path)</p>"
            // A test listens there: a page that is shown may ask for none of this.
            let arguments = ProcessInfo.processInfo.arguments
            if let i = arguments.firstIndex(of: "-page-port"), i + 1 < arguments.count {
                let there = "http://127.0.0.1:\(arguments[i + 1])"
                page += """
                    <img src=\(there)/image><link rel=stylesheet href=\(there)/style>
                    <link rel=preconnect href=\(there)><iframe src=\(there)/frame></iframe>
                    <video src=\(there)/video autoplay muted></video><object data=\(there)/object></object>
                    <style>@import url(\(there)/import);body{background-image:url(\(there)/behind)}</style>
                    <meta http-equiv=refresh content='0;url=\(there)/next'>
                    """
            }
            try? Data(page.utf8).write(to: url)
        } else {
            try? Data("A file from \(path)\n".utf8).write(to: url)
        }
        return url.path
    }
}
#endif
