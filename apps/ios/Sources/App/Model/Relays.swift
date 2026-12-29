// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The core calls its listeners from any thread, in order. These carry each call to the main thread
// in the same order. (A queue keeps order, unstructured tasks don't promise to.)

import Foundation

func onMain(_ work: @escaping @MainActor @Sendable () -> Void) {
    DispatchQueue.main.async { MainActor.assumeIsolated(work) }
}

final class MachinesRelay: MachinesListener {
    private let receive: @MainActor @Sendable ([MachineCard]) -> Void
    private let over: @MainActor @Sendable (String, String, AskOver) -> Void
    init(
        _ receive: @escaping @MainActor @Sendable ([MachineCard]) -> Void,
        over: @escaping @MainActor @Sendable (String, String, AskOver) -> Void
    ) {
        self.receive = receive
        self.over = over
    }

    func machines(machines: [MachineCard]) {
        let receive = receive
        onMain { receive(machines) }
    }

    func askOver(machine: String, ask: String, over: AskOver) {
        let end = self.over
        onMain { end(machine, ask, over) }
    }
}

enum ConversationEvent: Sendable {
    case items([Item], fresh: Bool, older: Bool)
    case sending([Sending])
    case session(Session)
    case screen(ScreenText?)
    case link(MachineLink)
    case ended
}

final class ConversationRelay: ConversationListener {
    private let receive: @MainActor @Sendable (ConversationEvent) -> Void
    init(_ receive: @escaping @MainActor @Sendable (ConversationEvent) -> Void) { self.receive = receive }

    private func pass(_ event: ConversationEvent) {
        let receive = receive
        onMain { receive(event) }
    }
    func items(items: [Item], fresh: Bool, older: Bool) { pass(.items(items, fresh: fresh, older: older)) }
    func sending(sending: [Sending]) { pass(.sending(sending)) }
    func session(session: Session) { pass(.session(session)) }
    func screen(screen: ScreenText?) { pass(.screen(screen)) }
    func link(link: MachineLink) { pass(.link(link)) }
    func ended() { pass(.ended) }
}

final class AccountRelay: AccountListener {
    private let receive: @MainActor @Sendable (AccountCard) -> Void
    init(_ receive: @escaping @MainActor @Sendable (AccountCard) -> Void) { self.receive = receive }

    func account(account: AccountCard) {
        let receive = receive
        onMain { receive(account) }
    }
}

final class JoinRelay: JoinListener {
    private let receive: @MainActor @Sendable (JoinStep) -> Void
    init(_ receive: @escaping @MainActor @Sendable (JoinStep) -> Void) { self.receive = receive }

    func step(step: JoinStep) {
        let receive = receive
        onMain { receive(step) }
    }
}

final class PairRelay: PairListener {
    private let receive: @MainActor @Sendable (PairStep) -> Void
    init(_ receive: @escaping @MainActor @Sendable (PairStep) -> Void) { self.receive = receive }

    func step(step: PairStep) {
        let receive = receive
        onMain { receive(step) }
    }
}

/// Upload and download progress, with a way to stop.
final class TransferRelay: TransferProgress, @unchecked Sendable {
    private let lock = NSLock()
    private var stopped = false
    private var reported = -1
    private var limit: UInt64
    private let receive: @MainActor @Sendable (Double) -> Void

    /// Stops by itself when the file turns out to be larger than the limit.
    init(limit: UInt64 = .max, _ receive: @escaping @MainActor @Sendable (Double) -> Void) {
        self.limit = limit
        self.receive = receive
    }

    func stop() { lock.withLock { stopped = true } }
    func allowAnySize() { lock.withLock { limit = .max } }

    func progress(done: UInt64, total: UInt64) -> Bool {
        let fraction = total > 0 ? Double(done) / Double(total) : 0
        let step = Int(fraction * 100)
        // Once per percent is enough for a bar.
        let (go, report) = lock.withLock { () -> (Bool, Bool) in
            let report = step != reported
            reported = step
            stopped = stopped || max(done, total) > limit
            return (!stopped, report)
        }
        if report {
            let receive = receive
            onMain { receive(fraction) }
        }
        return go
    }
}
