// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The expanded notification of an ask whose words the system's card would cut. It opens the sealed
// note itself, draws all of it, and offers Allow only once the end has been on the screen. A watch,
// or a card that fails to load, has only what the category has: no Allow.

import SwiftUI
import UIKit
@preconcurrency import UserNotifications
@preconcurrency import UserNotificationsUI

final class CardController: UIViewController, @preconcurrency UNNotificationContentExtension {
    private var host: UIHostingController<Shown>?
    /// The notification that the card shows. Its buttons answer this one and no other.
    private var shown: String?
    private var whole: Whole?
    private var offered = false
    private var fromTheStart = false
    /// What arrived while the card was open.
    private var later: [UNNotificationRequest] = []

    func didReceive(_ notification: UNNotification) {
        // Called again for another notification of the session that arrives while the card is open. The
        // buttons go on answering the one that was opened, so the card goes on showing that one.
        guard shown == nil || shown == notification.request.identifier else {
            later.append(notification.request)
            return
        }
        show(notification)
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        // Should the system open this one again, it is for another notification.
        shown = nil
        giveBack()
    }

    /// The system leaves off the lock screen what it gave to an open card. So it is posted again once the
    /// card is closed, unless somebody has answered it by then.
    private func giveBack() {
        guard !later.isEmpty else { return }
        nonisolated(unsafe) let requests = later
        later = []
        ProcessInfo.processInfo.performExpiringActivity(withReason: "Show what arrived") { expired in
            guard !expired else { return }
            let done = DispatchSemaphore(value: 0)
            Task.detached {
                let center = UNUserNotificationCenter.current()
                let waiting = Set(await center.deliveredNotifications().map(\.request.identifier))
                for request in requests where waiting.contains(request.identifier) {
                    center.removeDeliveredNotifications(withIdentifiers: [request.identifier])
                    try? await center.add(UNNotificationRequest(
                        identifier: request.identifier, content: request.content, trigger: nil))
                }
                done.signal()
            }
            done.wait()
        }
    }

    private func show(_ notification: UNNotification) {
        let content = notification.request.content
        let id = notification.request.identifier
        shown = id
        whole = nil
        offered = false
        extensionContext?.notificationActions = PushCategories.start(content.categoryIdentifier)
        fromTheStart = content.categoryIdentifier == PushCategories.cardChange
        // The words that the system has are there at once. All of them come when the note is open.
        draw(title: content.title, cut: content.body)
        guard let sealed = content.userInfo["kr"] as? String else { return }
        Task.detached(priority: .userInitiated) { [weak self] in
            guard let opened = try? openNote(sealed: sealed, keep: KeychainStore()),
                  let packed = opened.note.whole, let whole = readWhole(packed: packed) else { return }
            await self?.opened(id, title: opened.note.title, cut: content.body, whole: whole)
        }
    }

    private func opened(_ id: String, title: String, cut: String, whole: Whole) {
        guard shown == id else { return }
        self.whole = whole
        draw(title: title, cut: cut)
    }

    /// Every button comes here before the app gets it. One that answers goes on only for the
    /// notification that the card shows, once its end has been on the screen.
    func didReceive(
        _ response: UNNotificationResponse,
        completionHandler completion: @escaping (UNNotificationContentExtensionResponseOption) -> Void
    ) {
        let harmless = [PushCategories.deny, PushCategories.open].contains(response.actionIdentifier)
        guard response.notification.request.identifier == shown, harmless || offered || fromTheStart else {
            // The button was meant for another one: show that, with the buttons it starts with.
            show(response.notification)
            completion(.doNotDismiss)
            return
        }
        completion(.dismissAndForwardAction)
    }

    private func draw(title: String, cut: String) {
        let card = Shown(id: UUID(), card: CardView(
            title: title, cut: cut, whole: whole, waits: !fromTheStart,
            seen: { [weak self] in self?.offer() },
            tall: { [weak self] height in self?.fit(height) }))
        if let host {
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

    /// As tall as its words, up to what leaves room for the buttons. What is longer scrolls.
    private func fit(_ height: CGFloat) {
        let screen = view.window?.screen.bounds.height ?? 800
        let most = (screen * 0.52).rounded()
        let tall = min(height.rounded(.up), most)
        if abs(preferredContentSize.height - tall) > 0.5 {
            preferredContentSize = CGSize(width: view.bounds.width, height: tall)
        }
    }

    /// The end has been shown: now the buttons that answer. A change that may be allowed from the
    /// start has them already.
    private func offer() {
        guard !offered, !fromTheStart, let whole else { return }
        offered = true
        extensionContext?.notificationActions = PushCategories.shown(whole)
    }
}

/// A new card for each notification, so that nothing one has remembered goes over to the next.
private struct Shown: View {
    let id: UUID
    let card: CardView

    var body: some View { card.id(id) }
}
