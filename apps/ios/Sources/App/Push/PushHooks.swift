// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where notifications meet the app: the phone's push token, the buttons on a notification, and the
// quiet push that takes a notification away.

import UIKit
@preconcurrency import UserNotifications
import os

@MainActor
enum PushHooks {
    private static let log = Logger(subsystem: "to.kala.reach", category: "push")

    /// Buttons that are still at work. The connections stay open for them.
    private(set) static var answering = 0

    /// One pressed button, and whether anything was said about what became of it.
    @MainActor private final class Press {
        let request: UNNotificationRequest
        var spoke = false
        init(_ request: UNNotificationRequest) { self.request = request }
    }

    /// The system gave this phone a push token. The core registers it and gives every machine its
    /// own pass to push to it.
    static func registered(token: Data, core: any CoreProtocol) {
        let hex = token.map { String(format: "%02x", $0) }.joined()
        let sandbox = Bundle.main.object(forInfoDictionaryKey: "KRPushEnvironment") as? String == "development"
        let topic = Bundle.main.bundleIdentifier ?? ""
        Task {
            do {
                try await core.setPushToken(token: .apns(token: hex, sandbox: sandbox, topic: topic))
                Registration.shared.ended(nil)
            } catch {
                Registration.shared.ended(Trouble.words(error))
            }
        }
    }

    /// A button of a notification, pressed while the app was away. It returns when the machine has
    /// said yes or no, and the notification says which.
    static func handle(_ response: UNNotificationResponse, _ model: AppModel?) async {
        guard response.actionIdentifier != UNNotificationDismissActionIdentifier else { return }
        let press = Press(response.notification.request)
        answering += 1
        defer { answering -= 1 }
        let more = BackgroundTime("answer") {
            // The system is about to stop the app. With no word from the machine, nobody knows.
            guard !press.spoke else { return }
            let words = outcome("It may not have arrived. Open the app to check.", on: press.request, failed: true)
            UNUserNotificationCenter.current().add(words)
        }
        await run(response, press, model)
        more.end()
    }

    private static func run(_ response: UNNotificationResponse, _ press: Press, _ model: AppModel?) async {
        let shown = press.request.content
        // What a button does comes from the sealed note, and only on a notification that the extension
        // wrote: whoever delivers a push could pass it by and put other words over the note.
        let keep = KeychainStore()
        guard let sealed = shown.userInfo["kr"] as? String,
              let opened = try? openNote(sealed: sealed, keep: keep),
              wrote(shown, sealed: sealed, note: opened.note, keep: keep)
        else {
            await say("That didn't work. Open the app to try again.", on: press, failed: true)
            return
        }
        let note = opened.note
        // A push can be sent past the extension, which turns these away: an old one, and one whose
        // button was pressed before.
        guard !NoteChecks.isOld(note), !NoteChecks.again(sealed, in: "pressed") else {
            await say("That didn't work. Open the app to try again.", on: press, failed: true)
            return
        }
        do {
            if response.actionIdentifier == PushCategories.remove, case .paired(let phone, let name) = note.what {
                guard let model else { throw Trouble.Here(text: "Open the app to remove it.") }
                try await model.core.removePhone(machine: note.machine, phone: phone)
                await say("Removed \(name)", on: press, failed: false, inFront: true)
                return
            }
            guard let (answer, words) = answer(to: response, note: note) else {
                await say("That didn't work. Open the app to try again.", on: press, failed: true)
                return
            }
            let ask = asked(by: note).map { OpenAsk.key(note.machine, $0) }
            if let ask { model?.answeringOutside.insert(ask) }
            defer { if let ask { model?.answeringOutside.remove(ask) } }
            // The system gives a button about twenty seconds, and saying what happened needs some of it.
            try await answerFromPush(note: note, answer: answer, seconds: 15, keep: KeychainStore())
            // A sheet that still shows it goes on to the next one.
            if let ask { model?.withdrawn.insert(ask) }
            await say(words, on: press, failed: false)
        } catch Trouble.Refused(why: .alreadyAnswered, let text) {
            await say(text, on: press, failed: true, over: true)
        } catch Trouble.Refused(_, let text), Trouble.NotPaired(let text), Trouble.NoAnswer(let text) {
            // The machine said no, or didn't answer and may still have done it. Its words say which, so a
            // second try isn't asked for.
            await say(text, on: press, failed: true)
        } catch {
            await say("That didn't reach \(opened.machine). Open the app to try again.", on: press, failed: true)
        }
    }

    /// The extension marks what it writes.
    private static func wrote(
        _ shown: UNNotificationContent, sealed: String, note: Note, keep: KeychainStore
    ) -> Bool {
        if let mark = shown.userInfo["mark"] {
            return mark as? String == (try? NoteChecks.mark(sealed, keep: keep))
        }
        // Builds up to 122672 marked nothing, and their notifications stay on the screen when the app
        // is updated: one with no mark has to show the note as it is. Remove this once no notification
        // of such a build can be on a screen any more: two days after the last phone left it.
        return shown.title == note.title && shown.body == note.body && shown.subtitle.isEmpty
            && shown.categoryIdentifier == PushCategories.identifier(for: note.what)
    }

    private static func asked(by note: Note) -> String? {
        switch note.what {
        // The last one has buttons where all of its words are on the notification's card.
        case .permission(let ask), .question(let ask, _, _, _), .needsYou(let ask): ask
        default: nil
        }
    }

    private static func answer(to response: UNNotificationResponse, note: Note) -> (Answer, String)? {
        let action = response.actionIdentifier
        // The card's buttons answer what the card showed, which the notification couldn't.
        let category = response.notification.request.content.categoryIdentifier
        if [PushCategories.cardPermission, PushCategories.cardQuestion].contains(category),
           let whole = note.whole.flatMap({ readWhole(packed: $0) }) {
            guard !whole.question.isEmpty else {
                if action == PushCategories.allow, whole.allow { return (.allow(always: nil), "Allowed") }
                if action == PushCategories.deny { return (.deny(say: nil), "Denied") }
                return nil
            }
            return reply(to: response, question: whole.question, choices: whole.choices, free: whole.free)
        }
        switch note.what {
        case .permission:
            if action == PushCategories.allow { return (.allow(always: nil), "Allowed") }
            if action == PushCategories.deny { return (.deny(say: nil), "Denied") }
        case .question(_, let question, let choices, let free):
            return reply(to: response, question: question, choices: choices, free: free)
        default:
            break
        }
        return nil
    }

    private static func reply(
        to response: UNNotificationResponse, question: String, choices: [NoteChoice], free: Bool
    ) -> (Answer, String)? {
        let action = response.actionIdentifier
        if action == PushCategories.reply, free,
           let typed = (response as? UNTextInputNotificationResponse)?.userText, !typed.isEmpty {
            return (.replies(replies: [QuestionReply(question: question, choices: [], text: typed)]), typed)
        }
        if action.hasPrefix(PushCategories.choicePrefix),
           let index = Int(action.dropFirst(PushCategories.choicePrefix.count)), choices.indices.contains(index) {
            let choice = choices[index]
            return (.replies(replies: [QuestionReply(question: question, choices: [choice.id], text: nil)]),
                    choice.name)
        }
        return nil
    }

    /// Shows the outcome in place of the question. One that didn't take effect (`failed`) is loud, though
    /// the question can be `over` all the same: somebody else was faster.
    /// A button that brought the app to the front (`inFront`) needs a banner there to say anything.
    private static func say(
        _ words: String, on press: Press, failed: Bool, over: Bool = false, inFront: Bool = false
    ) async {
        let center = UNUserNotificationCenter.current()
        let request = press.request
        press.spoke = true
        do {
            try await center.add(outcome(words, on: request, failed: failed, inFront: inFront))
        } catch {
            // The question stays, so that there is still something to tap.
            log.error("What became of a button didn't show: \(error.localizedDescription)")
            return
        }
        center.removeDeliveredNotifications(withIdentifiers: [request.identifier])
        // The lock screen shows only the newest in full. A question that still waits comes first there, but
        // not before word that this one may be waiting too.
        if !failed || over { await Delivered.raise(besides: request) }
    }

    private static func outcome(
        _ words: String, on request: UNNotificationRequest, failed: Bool, inFront: Bool = false
    ) -> UNNotificationRequest {
        // A name of its own, so that nothing that takes the question away takes this along.
        outcome(
            words, id: request.identifier + "/outcome", title: request.content.title,
            thread: request.content.threadIdentifier, about: request.content.userInfo,
            failed: failed, inFront: inFront)
    }

    /// What became of something the person did, as a notification. `about` says which computer,
    /// session and question it was, for a tap on it.
    static func outcome(
        _ words: String, id: String, title: String, thread: String, about: [AnyHashable: Any],
        failed: Bool, inFront: Bool = false
    ) -> UNNotificationRequest {
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = words
        content.threadIdentifier = thread
        var info: [AnyHashable: Any] = ["outcome": true]
        info["machine"] = about["machine"]
        info["session"] = about["session"]
        // A tap on a failed answer brings the question back.
        if failed { info["ask"] = about["ask"] }
        content.userInfo = info
        content.interruptionLevel = failed ? .timeSensitive : inFront ? .active : .passive
        content.sound = failed ? .default : nil
        return UNNotificationRequest(identifier: id, content: content, trigger: nil)
    }

    /// A quiet push: the question was answered somewhere else, so its notification goes. What became of
    /// a button stays.
    static func arrived(_ userInfo: [AnyHashable: Any]) async -> UIBackgroundFetchResult {
        guard let sealed = userInfo["kr"] as? String,
              let opened = try? openNote(sealed: sealed, keep: KeychainStore()),
              case .over(let ask) = opened.note.what
        else { return .noData }
        let machine = opened.note.machine
        // By its identifier too: a notification that couldn't be opened says nothing else about itself.
        // A `kr` before 0.1.878 used the ask's own id; drop that once none is in use.
        await Delivered.remove {
            let info = $0.request.content.userInfo
            // A later one of the same name may have come first.
            let at = (info["at"] as? NSNumber)?.uint64Value ?? 0
            return info["outcome"] == nil && at <= opened.note.at
                && ($0.request.identifier == ask || opened.ids.contains($0.request.identifier)
                    || info["ask"] as? String == ask && info["machine"] as? String == machine)
        }
        await Delivered.keep(opened.note)
        return .newData
    }

    /// A session that is in front of the person needs no notification about it any more.
    static func seen(_ ref: SessionRef) {
        Task {
            await Delivered.remove {
                let info = $0.request.content.userInfo
                return info["outcome"] == nil && info["machine"] as? String == ref.machine
                    && info["session"] as? String == ref.session
            }
        }
    }

    /// Takes away the notification of an ask that was answered here.
    static func answered(machine: String, ask: String) {
        Task { await Delivered.remove(machine: machine) { waiting, _ in waiting == ask } }
    }

    /// Takes away what a machine that is connected doesn't ask any more, and everything that a machine
    /// that was removed from this phone asked.
    static func tidy(_ cards: [MachineCard]) async {
        // A machine that removed this phone asks nothing any more, like one that this phone removed.
        let known = Set(cards.filter { $0.link != .removed }.map(\.machine.id))
        // The machine's word comes before its push, so only a new notification can be ahead of it.
        let settled = Date().addingTimeInterval(-10)
        await Delivered.remove {
            let info = $0.request.content.userInfo
            guard info["outcome"] == nil, let ask = info["ask"] as? String,
                  let machine = info["machine"] as? String
            else { return false }
            guard known.contains(machine) else { return true }
            guard let card = cards.first(where: { $0.machine.id == machine }), card.link == .connected
            else { return false }
            return $0.date < settled && !card.waits.contains { $0.id == ask }
        }
    }
}
