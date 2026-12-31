// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

struct SessionRef: Hashable, Sendable, Codable {
    let machine: String
    let session: String
}

enum Route: Hashable, Codable {
    case session(SessionRef)
    case machine(String)
    case account
}

enum HomeTab: Hashable, Codable { case machines, settings }

/// How the pairing screen was asked for.
struct PairingRequest: Identifiable, Equatable {
    enum Start: Equatable { case camera, typing, link(String) }
    let id = UUID()
    var start: Start
}

struct NewSessionRequest: Identifiable, Equatable {
    let id = UUID()
    var machine: String?
}

/// An ask together with where it comes from.
struct OpenAsk: Identifiable, Equatable {
    let machine: Machine
    let session: Session?
    let ask: Ask
    /// An ask's id is its machine's own, so what is kept about one is kept under both. It is never used again,
    /// and stays when `kr` starts anew, unlike since when it waits.
    var id: String { Self.key(machine.id, ask.id) }
    static func key(_ machine: String, _ ask: String) -> String { "\(machine)/\(ask)" }
    var ref: SessionRef { SessionRef(machine: machine.id, session: ask.session) }
}

@MainActor @Observable
final class AppModel {
    let core: any CoreProtocol

    /// The last list the core gave, shown at once from the state of the last run.
    private(set) var machines: [MachineCard] = []
    /// The machines that were away when this phone last knew. Kept, as the app starts by looking for all.
    private var away: Set<String> = []

    var path: [Route] = [] {
        didSet { if let tapped, path.last != .session(tapped.ref) { self.tapped = nil } }
    }
    var tab: HomeTab = .machines
    var pairing: PairingRequest?
    var newSession: NewSessionRequest?
    /// The person has answered the offer of notifications, or iOS has asked. Kept, because the system
    /// may end the app before that, and nobody may be left without the question.
    private var offered = UserDefaults.standard.bool(forKey: AppModel.offeredKey)
    private static let offeredKey = "notifications.offered"
    /// iOS says that it has never asked. Looked up ahead: on a busy phone that can take a minute, and
    /// the end of pairing would stand still for it.
    private var canOffer = false
    /// A line that tells what went wrong with the last action.
    var problem: String?

    /// Asks that the person put off, the last one at the end. They never come up by themselves again, also once
    /// the app was ended, and stay on their session's row and in its conversation.
    private var putOff: [String] = [] {
        didSet { if keeps { UserDefaults.standard.set(putOff, forKey: Self.putOffKey) } }
    }
    static let putOffKey = "asks.put-off"
    /// The ask whose notification was tapped, until it is over or its page is left. It can come some seconds after
    /// the first list of a computer whose `kr` has only just started, so it is over once it was `there` and isn't
    /// any more, or hasn't come 15 seconds after that list.
    private var tapped: (ask: String, ref: SessionRef, there: Bool)?
    @ObservationIgnored private var tappedMissing: Task<Void, Never>?
    /// Asks whose turn didn't come before the sheet went. They come up when the app is opened the next time.
    private var unseen: Set<String> = []
    /// What the person has opened over a screen: a file, a page, a picker. The sheet waits.
    var covers: Set<UUID> = []
    /// Counts the notifications that were tapped, each of which closes what lies over the pages.
    private(set) var cleared = 0
    /// Asks that are answered or void, until the machine takes them off its list.
    var withdrawn: Set<String> = []
    /// Answers on their way, or confirmed a moment ago.
    var answering: [String: Answering] = [:]
    /// Asks that a button of a notification answers now: whoever answers then, nobody was faster than this
    /// phone, or the notification says so.
    @ObservationIgnored var answeringOutside: Set<String> = []
    /// Answers that haven't reached their computer, and messages that were reported as not sent:
    /// for when the app is left.
    @ObservationIgnored var deliveries: [String: Delivery] = [:]
    @ObservationIgnored var told: Set<String> = []
    /// By the ask's `id`.
    @ObservationIgnored var drafts: [String: AnswerDraft] = [:]
    /// The computers that keep a tap waiting, until they answer or it has failed.
    var slow: [String] = []
    /// How each ask that ended did so, so that a screen showing it can say who was faster.
    private(set) var ended: [String: AskOver] = [:]
    /// The session on screen, whose asks show in its conversation already.
    var onScreen: SessionRef?
    /// The session of the screen at the top of the path, also while a web app covers it.
    @ObservationIgnored var shown: SessionRef? {
        didSet { if let tapped, let shown, shown != tapped.ref { self.tapped = nil } }
    }
    /// The session whose Terminal is in front: its asks don't show there, so the sheet brings them.
    var inTerminal: SessionRef?

    /// Whether the screen shows what this session asks already: as a card in its conversation, or
    /// for a dialog of the screen, as that screen in its Terminal.
    func hasCard(_ open: OpenAsk) -> Bool {
        guard open.ref == onScreen else { return false }
        if case .inTerminal = open.ask.what { return true }
        return open.ref != inTerminal
    }
    /// The keyboard is up for a session, so a sheet must not jump in front of the typing.
    var typing = false
    /// The session whose Terminal was asked for, until its screen has turned to it.
    var terminalWanted: SessionRef?

    /// What this phone just started, by session, until that program is in front there.
    private var starting: [SessionRef: String] = [:]

    /// The account as the core last told it.
    private(set) var account = AccountCard(email: nil, devices: [], waiting: [])
    /// The account page is up, from the first screen or from Settings.
    var accountShown = false
    /// The comparison sheet that rose by itself.
    var join: JoinRequest?
    /// What rose or was started since the app opened. It does not rise again until the next time.
    @ObservationIgnored var offeredNow: Set<String> = []
    /// The sheet of `join` is on the screen, not only asked for.
    var joinUp = false
    /// Numbers are being compared, so nothing comes up over them.
    var comparing = false
    /// The sheet that asks for an answer is up, and no other sheet can come over it.
    var askUp = false
    /// The account page, from the first screen.
    var accountSheet = false
    /// The app's own sheets that are on the screen, by what asked for them.
    var sheetsUp: Set<UUID> = []
    /// Nothing stands in front of the screen.
    var nothingOver: Bool { covers.isEmpty && sheetsUp.isEmpty && !askUp }
    let accountPage = UUID()
    /// The one that is asked for.
    var sheetAsked: UUID? { pairing?.id ?? newSession?.id ?? (accountSheet ? accountPage : nil) ?? join?.id }
    /// One is on its way out. What came up over it would go with it, and count as answered.
    var sheetLeaves: Bool {
        !sheetsUp.isSubset(of: [pairing?.id, newSession?.id, accountSheet ? accountPage : nil, join?.id].compactMap(\.self))
    }
    /// The account's warning has brought its page up, since the app opened.
    @ObservationIgnored var warned = false
    /// New things on the account that the person said "Not now" to.
    var declined = Set(UserDefaults.standard.stringArray(forKey: AppModel.declinedKey) ?? [])

    @ObservationIgnored private var watch: Watch?
    @ObservationIgnored private var tidied: [String] = []
    @ObservationIgnored private var tidying: Task<Void, Never>?
    @ObservationIgnored private var accountWatch: AccountWatch?
    @ObservationIgnored private var stores: [SessionRef: ConversationStore] = [:]
    /// Messages kept from before the app was ended, for conversations not opened since.
    @ObservationIgnored private var unwritten: [SessionRef: Kept.Message] = [:]
    /// Where the person stopped in each conversation, from before the app was ended too.
    @ObservationIgnored private var stopped: [SessionRef: Stopped] = [:]
    /// Not with the stand-in core: its sessions come and go with each run.
    @ObservationIgnored private let keeps: Bool

    init(core: any CoreProtocol, keeps: Bool = true) {
        self.core = core
        self.keeps = keeps
        machines = core.machines()
        #if DEBUG
        // The stand-in computers have been there for a while. A new simulator can take minutes to say
        // whether it was asked about notifications.
        if core is FakeCore {
            offered = !machines.isEmpty
            canOffer = true
        }
        #endif
        if keeps {
            restore(Kept.read())
            away = Set(UserDefaults.standard.stringArray(forKey: "away") ?? [])
            putOff = UserDefaults.standard.stringArray(forKey: Self.putOffKey) ?? []
        }
        noteAway()
        noteResuming()
        Task {
            if await Notifications.status() == .notDetermined { canOffer = true } else { offerAnswered() }
        }
        let known = machines.map(\.machine.id)
        Task { await WebStores.keep(only: known) }
        watch = core.watchMachines(listener: MachinesRelay(
            { [weak self] cards in
                self?.machines = cards
                self?.noteAway()
                self?.noteResuming()
                self?.arrived()
                self?.passTapped()
                self?.tidy()
            },
            over: { [weak self] machine, ask, over in self?.ended[OpenAsk.key(machine, ask)] = over }))
        accountWatch = core.watchAccount(listener: AccountRelay { [weak self] card in
            self?.account = card
            self?.offerIfNew()
        })
    }

    // MARK: Looking things up

    var hasMachines: Bool { !machines.isEmpty }

    func card(_ machine: String) -> MachineCard? { machines.first { $0.machine.id == machine } }

    /// It is away, or it was and is only being looked for: its sessions don't come before it does.
    func isAway(_ card: MachineCard) -> Bool {
        switch card.link {
        case .connecting, .offline: away.contains(card.machine.id)
        default: card.asleep
        }
    }

    private func noteAway() {
        let now = Set(machines.filter(isAway).map(\.machine.id))
        guard now != away else { return }
        away = now
        if keeps { UserDefaults.standard.set(now.sorted(), forKey: "away") }
    }

    func session(_ ref: SessionRef) -> Session? {
        card(ref.machine)?.sessions.first { $0.id == ref.session }
    }

    /// The sessions that one can go to from this one, in the order of the first screen. Of a computer that
    /// is off, or took this phone off, that is only the one that is open.
    func sessions(from ref: SessionRef) -> [(card: MachineCard, sessions: [Session])] {
        machines.compactMap { card in
            let shut = card.gone || isAway(card)
            let there = card.sessions.filter { !shut || card.machine.id == ref.machine && $0.id == ref.session }
            return there.isEmpty ? nil : (card, there)
        }
    }

    /// Every ask that waits.
    var openAsks: [OpenAsk] { askCards.filter { $0.ask.page == nil } }

    /// Everything that has a card in its session: what waits, the one that has waited longest first, and after
    /// all of them a page that somebody opened.
    var askCards: [OpenAsk] {
        let there = machines.filter { !$0.gone }.flatMap { card in
            card.asks.filter { !withdrawn.contains(OpenAsk.key(card.machine.id, $0.id)) }.map { ask in
                OpenAsk(machine: card.machine, session: card.sessions.first { $0.id == ask.session }, ask: ask)
            }
        }
        // In steps: the compiler of Xcode 26 gives up on one comparison of it all.
        return there.sorted { one, other in
            let first = one.ask.page == nil
            guard first == (other.ask.page == nil) else { return first }
            return (one.ask.since, one.id) < (other.ask.since, other.id)
        }
    }

    /// Those that can be answered now, which are the ones that count. One of a computer that is
    /// offline stays in its session.
    var waitingAsks: [OpenAsk] {
        openAsks.filter { card($0.machine.id)?.link.isConnected == true }
    }

    /// Those that a sheet which is up keeps: their computer is there or on the way back. Leaving the
    /// app for a moment sets every computer to connecting, and must not take a half-written answer.
    var standingAsks: [OpenAsk] {
        openAsks.filter { card($0.machine.id)?.live == true }
    }

    /// The asks that should come up by themselves.
    var asksToShow: [OpenAsk] {
        let opened = openedAsk
        return waitingAsks.filter {
            !putOff.contains($0.id) && !unseen.contains($0.id)
                // Its page may still be on the way, and shows it then.
                && (opened == nil || $0.id == opened && $0.ref == onScreen)
        }
    }

    /// The ask whose notification was tapped, while its page is open. No other one comes over it.
    var openedAsk: String? {
        guard let tapped, card(tapped.ref.machine)?.live == true else { return nil }
        return tapped.ask
    }

    func putOff(_ ask: String) {
        if tapped?.ask == ask { tapped = nil }
        // Its answer is on the way. Should that fail, it comes up when the app is opened the next time.
        if answering[ask]?.state == .sending { return leaveUnseen([ask]) }
        // Only by number, and not once it has left its computer's list: when `kr` has started again an ask isn't
        // in the list for a moment, and then comes back under the same id.
        putOff = putOff.filter { $0 != ask }.suffix(199) + [ask]
    }
    func leaveUnseen(_ asks: [String]) { unseen.formUnion(asks) }
    /// Its notification was tapped. Its session shows it, unless the Terminal is in front there, or about to be.
    /// A dialog of the screen shows in the Terminal too.
    func bringBack(_ ask: String, of ref: SessionRef) {
        guard ref == (inTerminal ?? terminalWanted) else { return }
        if case .inTerminal = openAsks.first(where: { $0.id == ask })?.ask.what { return }
        putOff.removeAll { $0 == ask }
        unseen.remove(ask)
    }
    /// The app was opened again.
    func bringBackUnseen() { unseen = [] }

    /// A notification was tapped, and what it leads to must not come up behind something. Only comparing numbers
    /// and signing in stay. A code is typed again in ten seconds.
    func clearAway() {
        // The words stay. The keyboard would keep the question to one line, or the sheet from rising.
        Commands.putKeyboardAway()
        (pairing, newSession) = (nil, nil)
        // It came back with the app and isn't on the screen yet, so it doesn't hear of the tap.
        if accountSheet, !sheetsUp.contains(accountPage) { (accountSheet, accountShown) = (false, false) }
        cleared += 1
    }

    /// The notification of an ask was tapped.
    func openAsk(_ ask: String, of ref: SessionRef) {
        bringBack(ask, of: ref)
        open(ref)
        tappedMissing?.cancel()
        tappedMissing = nil
        tapped = (ask, ref, there: false)
        passTapped()
    }

    /// The name of a program that is on its way in a session: started from this phone and not yet in
    /// front, or an agent in front that hasn't said what it can do. One can be so until its question
    /// about a new folder is answered.
    func startingName(_ ref: SessionRef) -> String? {
        let session = session(ref)
        if let session, session.isAgent, session.commands.isEmpty { return session.displayName }
        return awaitedName(ref)
    }

    /// A program that this phone started and that isn't in front yet: what is typed now would go to
    /// the shell. Once it is there, the computer keeps a message until the program can take it, or
    /// says why it can't, whatever buttons it has.
    func awaitedName(_ ref: SessionRef) -> String? {
        let session = session(ref)
        guard let app = starting[ref], !(session.map { inFront(app, $0) } ?? false) else { return nil }
        return card(ref.machine)?.apps.first { $0.id == app }?.name
    }

    /// An alias reports the program that it runs, not its own name.
    private func inFront(_ app: String, _ session: Session) -> Bool {
        app.hasPrefix("alias/") ? session.app != "shell" : session.app == app
    }

    private func arrived() {
        for (ref, app) in starting where session(ref).map({ inFront(app, $0) }) == true { starting[ref] = nil }
    }

    /// Once the tapped ask is over, the others may come.
    private func passTapped() {
        guard let tapped, card(tapped.ref.machine)?.link.isConnected == true else { return }
        if openAsks.contains(where: { $0.id == tapped.ask }) {
            self.tapped?.there = true
        } else if tapped.there {
            self.tapped = nil
        } else if tappedMissing == nil {
            tappedMissing = Task { [weak self] in
                guard (try? await Task.sleep(for: .seconds(15))) != nil, let self, let tapped = self.tapped,
                      !tapped.there else { return }
                // `kr` gives a question that its first list came without another name. Its card is on the page.
                self.tapped = openAsks.first { $0.ref == tapped.ref }.map { ($0.id, tapped.ref, there: true) }
            }
        }
    }

    /// When what waits on a machine changes, the notifications that are over go. After a moment:
    /// right after a connection a machine may not have all of what waits back yet, if its kr has
    /// only just started again.
    private func tidy() {
        let waiting = machines.map {
            "\($0.machine.id) \($0.link == .connected) \($0.link == .removed) \($0.waits.map(\.id))"
        }
        guard waiting != tidied else { return }
        tidied = waiting
        tidying?.cancel()
        tidying = Task { [weak self] in
            try? await Task.sleep(for: .seconds(15))
            guard !Task.isCancelled, let self else { return }
            await PushHooks.tidy(machines)
        }
    }

    // MARK: Kept over the app being ended

    private func restore(_ kept: Kept) {
        // Only what is still there.
        path = kept.path.filter { route in
            switch route {
            case .session(let ref): session(ref) != nil
            case .machine(let id): card(id) != nil
            case .account: true
            }
        }
        if kept.terminal, path.last == kept.path.last, case .session(let ref)? = path.last { terminalWanted = ref }
        tab = kept.tab
        accountSheet = kept.account
        accountShown = kept.account
        // For typing: a code was being typed, and this asks for no camera. Not for the first computer
        // once it is there: that pairing went through before the app was ended.
        if kept.pairing, offered || machines.isEmpty { pairing = PairingRequest(start: .typing) }
        drafts = kept.answers
        unwritten = kept.messages
        stopped = kept.stopped ?? [:]
    }

    /// The app is in front again after it was away.
    func comesBack() {
        if let onScreen { stores[onScreen]?.comesBack() }
    }

    /// The app leaves the front. What comes under the app switcher isn't seen any more.
    func leaves() { stores.values.forEach { $0.reads(false) } }

    /// As the app leaves the front, after which the system may end it without a word.
    func keep() {
        guard keeps else { return }
        for (ref, store) in stores { stopped[ref] = store.stopped }
        var path = path
        // A swipe changes the session shown and leaves the path as it was.
        if case .session? = path.last, let shown { path[path.count - 1] = .session(shown) }
        var messages = unwritten
        for (ref, store) in stores { messages[ref] = store.kept }
        // What was written to a computer that has been removed from this phone goes with it.
        messages = messages.filter { card($0.key.machine) != nil }
        // A half-written answer is kept for as long as its question waits.
        let open = Set(openAsks.map(\.id))
        // A computer that has just started doesn't name all its sessions yet, so time decides.
        stopped = stopped.filter { card($0.key.machine) != nil && $0.value.seen > .now.addingTimeInterval(-30 * 86_400) }
        var terminal = false
        if case .session(let ref)? = path.last { terminal = ref == (inTerminal ?? terminalWanted) }
        Kept(
            path: path, terminal: terminal, tab: tab, account: accountSheet, pairing: pairing != nil,
            messages: messages, answers: drafts.filter { open.contains($0.key) }, stopped: stopped
        ).write()
    }

    // MARK: Conversations

    /// One store per session, so that coming back shows what was there at once.
    func conversation(_ ref: SessionRef) -> ConversationStore {
        if let store = stores[ref] { return store }
        let store = ConversationStore(core: core, ref: ref, session: session(ref))
        stores[ref] = store
        if let stopped = stopped[ref] { store.restore(stopped) }
        if let message = unwritten.removeValue(forKey: ref) {
            store.restore(message)
            if !message.files.isEmpty {
                // A view asks for the store while it draws, so this is said after.
                Task { problem = "What you were attaching didn't go. Attach it again." }
            }
        }
        return store
    }

    func forget(_ ref: SessionRef) {
        stores[ref]?.stop()
        stores[ref] = nil
        unwritten[ref] = nil
        stopped[ref] = nil
    }

    // MARK: Going places

    func open(_ ref: SessionRef) {
        newSession = nil
        // A swipe changes the session shown and leaves the path as it was, so the screen decides.
        // Before the screen is there, as after a restore, the path does.
        if case .session(let last)? = path.last, (shown ?? last) == ref { return }
        path.append(.session(ref))
    }

    /// Opens a session on its Terminal, for what only the terminal can answer.
    func openTerminal(_ ref: SessionRef) {
        terminalWanted = ref
        open(ref)
    }

    // MARK: Actions

    func start(machine: String, app: String?, folder: String?, window: Bool) async throws {
        let id = try await core.start(machine: machine, app: app, folder: folder, window: window)
        // New session begins with what was started last, whichever button that was.
        UserDefaults.standard.set(machine, forKey: "start.machine")
        UserDefaults.standard.set(app ?? "", forKey: "start.app.\(machine)")
        if let folder { UserDefaults.standard.set(folder, forKey: "start.folder.\(machine)") }
        newSession = nil
        let ref = SessionRef(machine: machine, session: id)
        // An alias for something that is no agent may be done before it is ever seen in front.
        let plain = app == "shell"
            || app?.hasPrefix("alias/") == true && card(machine)?.apps.first { $0.id == app }?.agent != true
        if let app, !plain {
            starting[ref] = app
            arrived()
            // A program that ended at once never shows in front. What it printed does.
            Task {
                try? await Task.sleep(for: .seconds(10))
                starting[ref] = nil
            }
        }
        open(ref)
    }

    /// The programs that offered to take up an earlier conversation. At work an agent doesn't offer it, and
    /// just then somebody asks whether it can be ended.
    @ObservationIgnored private var resuming: Set<String> = []

    private func noteResuming() {
        // A shell's own commands may have that picture too.
        for session in machines.flatMap(\.sessions)
        where session.isAgent && session.commands.contains(where: { $0.icon == "resume" }) {
            if let app = session.app { resuming.insert(app) }
        }
    }

    /// What ending a session would stop, or nothing if nothing runs in it.
    func wouldStop(_ session: Session) -> String? {
        if session.isAgent { return session.displayName }
        switch session.state {
        // A command that waits for a password runs as much as one that works.
        case .working, .needsYou: return session.displayName
        default: break
        }
        // An editor or other program that waits for the person may hold work that isn't saved.
        return session.app == "shell" ? nil : session.displayName
    }

    /// What to say before ending a session, or nothing if ending it loses nothing. A computer that
    /// can't be reached may run something by now that this phone hasn't heard of.
    func endWarning(_ ref: SessionRef, _ session: Session) -> String? {
        let unsure = card(ref.machine)?.link.isConnected == true ? nil : session.displayName
        if let stops = wouldStop(session) ?? unsure {
            let resumes = session.isAgent && session.app.map(resuming.contains) == true
            return "\(stops) stops." + (resumes ? " You can continue this conversation later." : "")
        }
        let failed = card(ref.machine)?.unsent.contains(ref.session) == true
        if failed || stores[ref]?.draft.isEmpty == false || unwritten[ref]?.text.isEmpty == false {
            return "What you haven't sent is lost."
        }
        return nil
    }

    func end(_ ref: SessionRef) {
        if case .session? = path.last, shown == ref {
            path.removeLast()
            shown = nil
        }
        Task {
            do {
                try await core.close(machine: ref.machine, session: ref.session)
                forget(ref)
            } catch {
                problem = Trouble.words(error)
            }
        }
    }

    /// Does something that can fail and says so in one line if it does.
    func attempt(_ work: @escaping @MainActor () async throws -> Void) {
        Task {
            do { try await work() } catch { problem = Trouble.words(error) }
        }
    }

    /// Notifications are offered at the end of pairing, on that screen. This is for everybody who got
    /// past it: the app was ended first, the screen was closed before the computer had answered, or the
    /// computers come from the account.
    var owesOffer: Bool { mayOffer && (hasMachines || signedIn) }

    /// Neither iOS nor the app has asked: after "Not now" a further computer brings no offer.
    var mayOffer: Bool { canOffer && !offered }

    func offerAnswered() {
        offered = true
        UserDefaults.standard.set(true, forKey: Self.offeredKey)
    }

    /// Opened from a `kalareach:` link. The person confirms before anything happens.
    func open(url: URL) {
        guard url.scheme == Brand.pairScheme else { return }
        pairing = PairingRequest(start: .link(url.absoluteString))
    }
}

extension Trouble {
    /// The core's errors are whole sentences for the person.
    static func words(_ error: any Error) -> String {
        guard let trouble = error as? Trouble else { return "That didn't work." }
        switch trouble {
        case .Refused(_, let text), .NoAnswer(let text), .NotPaired(let text), .BadCode(let text), .Full(let text),
            .Here(let text):
            return text
        }
    }
}
