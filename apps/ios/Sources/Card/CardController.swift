// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The expanded notification of an ask whose words the system cuts. The system's own words stand below
// it from the start. The card opens the sealed note, draws all of it above them, and offers Allow only
// once the end has been on the screen. A watch, or a card that fails to load, has only what the
// category has: no Allow.

import SwiftUI
import UIKit
@preconcurrency import UserNotifications
@preconcurrency import UserNotificationsUI

final class CardController: UIViewController, @preconcurrency UNNotificationContentExtension {
    private var host: UIHostingController<Shown>?
    /// The notification that the card shows, or showed last. Its buttons answer this one and no other.
    private var shown: String?
    private var whole: Whole?
    /// That notification's sealed note.
    private var sealed: String?
    /// How wide the card was when its words were broken into lines.
    private var wide: CGFloat = 0
    private var offered = false
    /// The sealed note whose end has been on the screen. It stays when iOS takes the card away to ask who
    /// is there, before a button comes here.
    private var ended: String?
    private var fromTheStart = false
    /// What arrived while the card was open.
    private var later: [UNNotificationRequest] = []
    private var closed = false
    /// The card was closed: should the system open this one again, it is for another notification.
    private var over = false
    /// How much room the system's words and the first buttons leave.
    private var room: CGFloat = 0

    func didReceive(_ notification: UNNotification) {
        // Called again for another notification of the session that arrives while the card is open. The
        // buttons go on answering the one that was opened, so the card goes on showing that one.
        guard !closed, over || shown == nil || shown == notification.request.identifier else {
            later.append(notification.request)
            if closed { giveBack() }
            return
        }
        show(notification)
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        closed = false
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        (closed, over) = (true, true)
        giveBack()
    }

    /// The system leaves off the lock screen what it gave to an open card. So it is posted again once the
    /// card is closed, unless somebody has answered it by then. For a moment after that the system still
    /// takes the card for open and gives it what is posted: then it is posted once more.
    private func giveBack() {
        guard !later.isEmpty else { return }
        nonisolated(unsafe) let requests = later
        later = []
        ProcessInfo.processInfo.performExpiringActivity(withReason: "Show what arrived") { expired in
            guard !expired else { return }
            let done = DispatchSemaphore(value: 0)
            Task.detached {
                try? await Task.sleep(for: .seconds(2))
                await Delivered.post(requests)
                done.signal()
            }
            done.wait()
        }
    }

    private func show(_ notification: UNNotification) {
        let content = notification.request.content
        shown = notification.request.identifier
        over = false
        whole = nil
        offered = false
        sealed = content.userInfo["kr"] as? String
        if ended != sealed { ended = nil }
        if let sealed, let opened = try? openNote(sealed: sealed, keep: KeychainStore()) {
            whole = opened.note.whole.flatMap { readWhole(packed: $0) } ?? Self.explained(opened.note)
        }
        let answers = content.categoryIdentifier == PushCategories.cardChoices ? whole.map(PushCategories.shown) : nil
        fromTheStart = answers != nil || content.categoryIdentifier == PushCategories.cardChange
        let buttons = answers ?? PushCategories.start(content.categoryIdentifier)
        extensionContext?.notificationActions = buttons
        measure(content, buttons: buttons.count)
        draw()
    }

    /// A question that the notification shows whole, for the card to say what each choice means.
    private static func explained(_ note: Note) -> Whole? {
        guard case .question(_, let question, let choices, let free) = note.what else { return nil }
        return Whole(folder: "", title: "", text: note.body, changed: "", lines: [], allow: false,
                     question: question, choices: choices, free: free)
    }

    /// Every button comes here before the app gets it. One that answers goes on only for the
    /// notification that the card shows, once its end has been on the screen.
    func didReceive(
        _ response: UNNotificationResponse,
        completionHandler completion: @escaping (UNNotificationContentExtensionResponseOption) -> Void
    ) {
        let harmless = [PushCategories.deny, PushCategories.open].contains(response.actionIdentifier)
        let pressed = response.notification.request.content.userInfo["kr"] as? String
        let read = fromTheStart || ended != nil && ended == pressed
        guard response.notification.request.identifier == shown, harmless || read else {
            // The button was meant for another one: show that, with the buttons it starts with.
            show(response.notification)
            completion(.doNotDismiss)
            return
        }
        completion(.dismissAndForwardAction)
    }

    private func draw() {
        guard let whole else {
            // The system's words are all there is.
            host?.view.isHidden = true
            preferredContentSize = CGSize(width: view.bounds.width, height: 1)
            return
        }
        wide = view.bounds.width
        let card = Shown(id: UUID(), card: CardView(
            whole: whole, waits: !fromTheStart, wide: wide, most: most, fits: fits,
            seen: { [weak self] in self?.offer() },
            tall: { [weak self] height in self?.fit(height) }))
        if let host {
            host.view.isHidden = false
            host.rootView = card
            return
        }
        let host = UIHostingController(rootView: card)
        host.view.backgroundColor = .clear
        addChild(host)
        host.view.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(host.view)
        NSLayoutConstraint.activate([
            host.view.topAnchor.constraint(equalTo: view.topAnchor),
            host.view.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            host.view.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            host.view.trailingAnchor.constraint(equalTo: view.trailingAnchor),
        ])
        host.didMove(toParent: self)
        self.host = host
    }

    private var screen: CGFloat { view.window?.screen.bounds.height ?? 800 }

    /// Whether that is enough to read in.
    private var fits: Bool { room >= screen * 0.25 }

    /// The most that the card takes: what is left, but not nearly all. With large text the system scrolls
    /// its own words away, and there is room.
    private var most: CGFloat { (fits ? min(room, screen * 0.4) : screen * 0.4).rounded(.down) }

    /// What the system's words and buttons take, by the sizes of the system's own text. A little too much
    /// rather than too little.
    private func measure(_ content: UNNotificationContent, buttons: Int) {
        let font = UIFont.preferredFont(forTextStyle: .subheadline)
        let words = (content.body as NSString).boundingRect(
            with: CGSize(width: view.bounds.width - 104, height: .greatestFiniteMagnitude),
            options: [.usesLineFragmentOrigin, .usesFontLeading], attributes: [.font: font], context: nil).height
        let above = words + (content.subtitle.isEmpty ? 3 : 4) * font.lineHeight + 24
        let buttons = CGFloat(buttons) * UIFontMetrics(forTextStyle: .body).scaledValue(for: 44) + 40
        // The clock's line above and the edge below.
        room = screen - 110 - above - buttons
    }

    /// As tall as its words, as far as there is room. What is longer scrolls.
    private func fit(_ height: CGFloat) {
        let tall = min(height.rounded(.up), most)
        if abs(preferredContentSize.height - tall) > 0.5 {
            preferredContentSize = CGSize(width: view.bounds.width, height: tall)
        }
    }

    /// The end has been shown: now the buttons that answer. A change that may be allowed from the
    /// start has them already.
    private func offer() {
        guard !offered, !fromTheStart, let whole else { return }
        // The phone was turned since: words may be cut off at the side.
        guard abs(view.bounds.width - wide) < 1 else { return draw() }
        offered = true
        ended = sealed
        extensionContext?.notificationActions = PushCategories.shown(whole)
    }
}

/// A new card for each notification, so that nothing one has remembered goes over to the next.
private struct Shown: View {
    let id: UUID
    let card: CardView

    var body: some View { card.id(id) }
}
