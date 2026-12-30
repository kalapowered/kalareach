// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The expanded notification of an ask whose words the system's card would cut. It opens the sealed
// note itself, draws all of it, and offers Allow only once the end has been on the screen. A watch,
// or a card that fails to load, has only what the category has: no Allow.

import SwiftUI
import UIKit
@preconcurrency import UserNotifications
@preconcurrency import UserNotificationsUI

final class CardController: UIViewController, UNNotificationContentExtension {
    private var host: UIHostingController<CardView>?
    private var whole: Whole?
    private var offered = false
    private var fromTheStart = false

    func didReceive(_ notification: UNNotification) {
        let content = notification.request.content
        var title = content.title
        whole = nil
        offered = false
        fromTheStart = content.categoryIdentifier == PushCategories.cardChange
        if let sealed = content.userInfo["kr"] as? String,
           let opened = try? openNote(sealed: sealed, keep: KeychainStore()),
           let packed = opened.note.whole {
            whole = readWhole(packed: packed)
            title = opened.note.title
        }
        draw(CardView(title: title, whole: whole, waits: !fromTheStart,
                      seen: { [weak self] in self?.offer() },
                      tall: { [weak self] height in self?.fit(height) }))
    }

    private func draw(_ card: CardView) {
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
