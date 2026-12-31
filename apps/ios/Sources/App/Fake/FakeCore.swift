// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A core without machines, for pictures and for trying screens: `-fake demo` and the other names in
// FakeData. Built into debug builds only.

#if DEBUG
import UIKit

final class FakeCore: CoreProtocol, @unchecked Sendable {
    let world: FakeWorld
    private let scenario: String
    private weak var shown: FakeTerminal?

    @MainActor
    init(_ scenario: String) {
        self.scenario = scenario
        world = FakeWorld(scenario)
    }

    @MainActor
    static func fromArguments() -> FakeCore? {
        let arguments = ProcessInfo.processInfo.arguments
        guard let i = arguments.firstIndex(of: "-fake"), i + 1 < arguments.count else { return nil }
        return FakeCore(arguments[i + 1])
    }

    /// The app calls every function that isn't `async` from the main thread.
    private func main<T: Sendable>(_ work: @MainActor (FakeWorld) -> T) -> T {
        MainActor.assumeIsolated { work(world) }
    }

    // MARK: Machines

    func active(active: Bool) { if active { main { $0.reached() } } }
    func networkChanged(online: Bool) {}
    func appearance(dark: Bool) {}
    func pushWaiting() -> [String] { [] }
    func pushBusy() -> Bool { false }
    func unconfirmed() -> [Unconfirmed] { main { $0.unconfirmed } }
    func machines() -> [MachineCard] { main { $0.cards } }

    func watchMachines(listener: any MachinesListener) -> Watch {
        main { $0.listener = listener }
        return FakeWatch(noHandle: .init())
    }

    func pair(code: String, listener: any PairListener) async throws -> String {
        try await world.pair(code, listener)
    }

    func removeMachine(machine: String) async throws { await world.removeMachine(machine) }
    func renameMachine(machine: String, name: String) async throws { await world.rename(machine, name) }
    func setSettings(machine: String, settings: MachineSettings) async throws {
        await world.settings(machine, settings)
    }
    func phones(machine: String) async throws -> [Phone] { await world.phones }
    func removePhone(machine: String, phone: String) async throws { await world.removePhone(phone) }

    // MARK: Sessions

    func start(machine: String, app: String?, folder: String?, window: Bool) async throws -> String {
        try await world.start(machine, app, folder)
    }

    func close(machine: String, session: String) async throws { await world.close(machine, session) }

    func folders(machine: String, like: String) async throws -> [String] {
        let all = ["work/shop", "work/api", "work/site", "Downloads", "work/docs"].map { "\(FakeData.home)/\($0)" }
        return like.isEmpty ? Array(all.prefix(4)) : all.filter { $0.localizedCaseInsensitiveContains(like) }
    }

    func appSeen(machine: String, app: String) {
        main { $0.seen(app: app, on: machine) }
    }

    func watchConversation(machine: String, session: String, listener: any ConversationListener) -> Conversation {
        main { $0.watch(machine, session, listener) }
        let conversation = FakeConversation(noHandle: .init())
        conversation.stopped = { [world] in
            MainActor.assumeIsolated { world.unwatch(machine, session, listener) }
        }
        conversation.earlier = { [world] in await world.older(machine, session) }
        conversation.again = { [world] in MainActor.assumeIsolated { world.sayAgain(machine, session) } }
        return conversation
    }

    func terminal(machine: String, session: String, fits: TermSize, screen: any TerminalScreen) -> RemoteTerminal {
        let terminal = FakeTerminal(noHandle: .init())
        main { $0.reached() }
        terminal.screen = screen
        shown = terminal
        terminal.typed = { [weak self] bytes in MainActor.assumeIsolated { self?.world.typedIntoTerminal(bytes) } }
        if scenario == "link-drops" {
            DispatchQueue.main.asyncAfter(deadline: .now() + 6) { [world] in
                MainActor.assumeIsolated { world.dropLink() }
            }
        }
        // In "full-screen" the program draws the whole screen, where nothing scrolls off, and takes
        // the mouse, as the agents do.
        let drawn = scenario == "full-screen"
            ? "\u{1B}[?1049h\u{1B}[?1000h\u{1B}[?1002h\u{1B}[?1006h\u{1B}[HDraws the whole screen\r\n"
            : FakeData.terminal
        DispatchQueue.main.async { screen.draw(bytes: Data(drawn.utf8)) }
        return terminal
    }

    func say(machine: String, session: String, front: UInt64, text: String, files: [Attachment], when: When) {
        main { $0.say(machine, session, text, files, when) }
    }

    func run(machine: String, session: String, front: UInt64, command: String, value: String?) async throws {
        try await world.run(machine, session, command, value)
    }

    func password(machine: String, session: String, prompt: UInt64, text: String) async throws {}

    func press(machine: String, session: String, front: UInt64, keys: [String]) {
        main { $0.press(machine, session, keys) }
    }

    func moveCursor(machine: String, session: String, front: UInt64, row: UInt32, col: UInt32) {
        main { $0.cursor(session, row, col) }
    }

    /// In "full-screen" each step is written out, so that a picture shows what was sent.
    func scroll(machine: String, session: String, front: UInt64, rows: Int32) {
        guard scenario == "full-screen" else { return }
        shown?.screen?.draw(bytes: Data((rows < 0 ? "up " : "down ").utf8))
    }

    func answer(machine: String, ask: String, answer: Answer) async throws {
        try await world.answer(machine, ask, answer)
    }

    // MARK: Palette

    func openPalette(machine: String, session: String) -> [PaletteEntry] { main { $0.palette(machine, session) } }
    func palette(machine: String, session: String) -> [PaletteEntry] { main { $0.palette(machine, session) } }
    func pin(command: String, pinned: Bool) { main { $0.pin(command, pinned) } }
    func movePin(command: String, to: UInt32) { main { $0.movePin(command, Int(to)) } }
    func hide(command: String, hidden: Bool) { main { $0.hide(command, hidden) } }

    // MARK: Files, web apps, notifications

    func upload(
        machine: String, session: String, path: String, name: String, progress: any TransferProgress
    ) async throws -> Attachment {
        for step in 1...5 {
            try await Task.sleep(for: .milliseconds(120))
            guard progress.progress(done: UInt64(step), total: 5) else {
                throw Trouble.Refused(why: .other, text: "Stopped.")
            }
        }
        return Attachment(name: name, file: FakeData.file(name, 1000, ""))
    }

    func download(machine: String, path: String, progress: any TransferProgress) async throws -> String {
        try await Task.sleep(for: .milliseconds(300))
        return await world.sample(path)
    }

    func openWebApp(machine: String, port: UInt16) async throws -> WebApp {
        FakeWebApp(noHandle: .init())
    }

    func setPushToken(token: PushToken?) async throws {}
    func notifiesFinished() -> Bool { main { $0.whenDone } }
    func setNotifyFinished(on: Bool) async throws { await MainActor.run { world.whenDone = on } }

    // MARK: The account

    func watchAccount(listener: any AccountListener) -> AccountWatch {
        main { $0.accountListener = listener }
        return FakeAccountWatch(noHandle: .init())
    }

    func sendCode(email: String) async throws {}
    func signIn(email: String, code: String) async throws -> AccountCard { try await world.signIn(email, code) }
    func signInAlone(email: String, code: String) async throws -> AccountCard {
        try await world.signIn(email, code, alone: true)
    }
    func signOut() async throws { await world.signOut() }
    func deleteAccount() async throws { await world.signOut() }
    func refreshAccount() async throws {}
    func removeDevice(device: String) async throws { await world.removeDevice(device) }

    func addComputer(device: String, listener: any JoinListener) -> Joining {
        main { $0.compare(device, listener) }
    }

    func addPhone(device: String, listener: any JoinListener) -> Joining {
        main { $0.compare(device, listener) }
    }

    func waitToBeAdded(listener: any JoinListener) -> Joining {
        main { $0.compare(nil, listener) }
    }

    func confirmLetIn() {
        main { $0.letInAnswered() }
    }

    func rejectLetIn() async throws {
        await world.signOut()
    }

    func dismissWarning() {
        main { $0.dismissWarning() }
    }

    func hideWaiting(line: Waiting) {
        main { $0.hideWaiting(line) }
    }
}

private final class FakeAccountWatch: AccountWatch, @unchecked Sendable {
    override func stop() {}
}

/// Says yes a moment after a number is tapped.
final class FakeJoining: Joining, @unchecked Sendable {
    var listener: (any JoinListener)?
    var done: (@MainActor () -> Void)?
    var computer = false

    override func pick(number: String) {
        let listener = listener
        let done = done
        let computer = computer
        listener?.step(step: computer ? .digits(digits: "47") : .confirming)
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(computer ? 3 : 1))
            done?()
        }
    }
    override func notMe() {
        listener?.step(step: .failed(text: "Nothing was let in. If you didn't just sign in on another phone, somebody can read your email: change its password.", again: false))
    }
    override func stop() { listener = nil }
}

private final class FakeWatch: Watch, @unchecked Sendable {
    override func stop() {}
}

private final class FakeConversation: Conversation, @unchecked Sendable {
    var earlier: @Sendable () async -> Void = {}
    override func older() async { await earlier() }
    override func output(item: String) async throws -> String {
        if item == FakeData.reported { return FakeData.report }
        return (1...400).map { "line \($0) of the whole output" }.joined(separator: "\n")
    }
    override func seen() {}
    var again: () -> Void = {}
    override func retry(sending: String, front: UInt64) { again() }
    override func cancel(sending: String) {}
    var stopped: () -> Void = {}
    override func stop() { stopped() }
}

private final class FakeTerminal: RemoteTerminal, @unchecked Sendable {
    var screen: (any TerminalScreen)?
    var typed: (Data) -> Void = { _ in }

    /// Echoes what is typed, so that typing can be seen.
    override func typeIn(bytes: Data) {
        typed(bytes)
        var echo = bytes == Data([13]) ? Data("\r\n% ".utf8) : bytes
        // Keys that move the cursor are written out, so that a picture shows what was sent.
        if bytes.first == 27 { echo = Data("^[".utf8) + bytes.dropFirst() }
        screen?.draw(bytes: echo)
    }
    override func fits(size: TermSize) {}
    override func stop() { screen = nil }
}

private final class FakeWebApp: WebApp, @unchecked Sendable {
    override func url(path: String) -> String {
        let page = """
            <meta name="viewport" content="width=device-width"><title>Shop</title>
            <body style="font:17px -apple-system;margin:24px"><h1>Checkout</h1>
            <p>Total <b>45.00</b></p><input placeholder="Discount code">
            """
        let encoded = page.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? ""
        return "data:text/html;charset=utf-8," + encoded
    }
    // Nothing ever breaks here.
    override func cut() async -> Bool {
        try? await Task.sleep(for: .seconds(86_400))
        return false
    }
    override func stop() {}
}
#endif
