// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Answering an ask. The card stays until the machine has confirmed, shows that for a moment, and
// says so if the answer didn't get through.

import Foundation

struct Answering: Equatable {
    enum State: Equatable {
        case sending
        case done
        case failed(String)
    }

    var ask: OpenAsk
    /// "Allowed", "Denied" or "Sent".
    var word: String
    var state: State
    /// The answer allows it, so the tick goes on that button.
    var allows: Bool
}

/// An answer that was tapped and hasn't reached its computer, or didn't.
struct Delivery {
    var ask: OpenAsk
    /// Why it didn't get there, once that is known.
    var failed: String?
}

/// What is half written on an ask's card. A card comes and goes with its screen, its sheet and its
/// computer, and this stays until the app is closed. A secret is not kept here.
struct AnswerDraft: Codable {
    var picked: [String: Set<String>] = [:]
    var typed: [String: String] = [:]
    /// "Tell it what to do instead" is open, and its words.
    var telling = false
    var say = ""
}

extension AppModel {
    func answer(_ open: OpenAsk, with answer: Answer) {
        let allows: Bool
        let word: String
        switch answer {
        case .allow: (allows, word) = (true, "Allowed")
        case .deny: (allows, word) = (false, "Denied")
        default: (allows, word) = (true, "Sent")
        }
        answering[open.id] = Answering(ask: open, word: word, state: .sending, allows: allows)
        Task {
            do {
                try await deliver(open, answer)
                PushHooks.answered(machine: open.machine.id, ask: open.ask.id)
                answering[open.id]?.state = .done
                drafts[open.id] = nil
                try? await Task.sleep(for: .milliseconds(600))
                withdrawn.insert(open.id)
                answering[open.id] = nil
            } catch {
                answering[open.id]?.state = .failed(Trouble.words(error))
            }
        }
    }

    /// Gives an answer to its computer and keeps track of it, so that an app that is left waits for
    /// it and says if it doesn't get there.
    func deliver(_ open: OpenAsk, _ answer: Answer) async throws {
        deliveries[open.id] = Delivery(ask: open)
        do {
            try await core.answer(machine: open.machine.id, ask: open.ask.id, answer: answer)
            deliveries[open.id] = nil
        } catch {
            deliveries[open.id]?.failed = Trouble.words(error)
            throw error
        }
    }

    /// The answer is on its way, or there.
    func isAnswered(_ open: OpenAsk) -> Bool {
        switch answering[open.id]?.state {
        case nil, .failed: false
        default: true
        }
    }

    /// The cards to draw: what waits or is open to be read, and what is being answered and is about to go.
    func cards(for ref: SessionRef) -> [OpenAsk] {
        var cards = askCards.filter { $0.ref == ref }
        // Before older ones: whoever has just read it on the notification answers what comes up.
        if let opened = cards.firstIndex(where: { $0.id == openedAsk }) { cards.insert(cards.remove(at: opened), at: 0) }
        for held in answering.values where held.ask.ref == ref {
            if case .failed = held.state { continue }
            if !cards.contains(where: { $0.id == held.ask.id }) { cards.insert(held.ask, at: 0) }
        }
        return cards
    }

    /// Interrupting makes what waits in that session void, so its cards go at once. Should the
    /// machine still wait a moment later, they come back.
    func interrupt(_ ref: SessionRef) {
        let ids = openAsks.filter { $0.ref == ref }.map(\.id)
        withdrawn.formUnion(ids)
        Task {
            try? await Task.sleep(for: .seconds(5))
            withdrawn.subtract(ids)
        }
    }
}
