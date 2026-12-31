// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The sheet that rises by itself when something waits, like a bank asking to confirm a payment: what,
// where, the exact command, Allow and Deny. Several come one after another. One that was answered "Not now"
// never comes up by itself again.

import SwiftUI

/// Presents the sheet over whatever is on screen, also over another sheet. The offer of notifications,
/// where somebody got past it, comes the same way once nothing else is up.
@MainActor
final class NeedsYouPresenter: NSObject, UISheetPresentationControllerDelegate {
    private weak var sheet: UIViewController?
    private weak var model: AppModel?
    /// The ask on the sheet.
    private var shown: String?
    /// The one that was on it when somebody began to pull it down. The next one may take its place before the
    /// sheet has gone, and nobody has read that.
    private var pulled: String?
    private var height: CGFloat = 420
    private var looking: Task<Void, Never>?

    private var stands: Bool { sheet?.presentingViewController != nil }

    /// `again` a second after it was asked before.
    func update(model: AppModel, active: Bool, again: Bool = false) {
        // Never in front of pairing or typing, and not for what the session on screen already shows.
        guard active, !stands, model.pairing == nil, !model.typing, !model.comparing,
              // One that is asked for and not up yet would never come: this one is in its way.
              (model.join != nil) == model.joinUp
        else { return }
        let asks = model.asksToShow.contains { !model.hasCard($0) }
        guard asks || model.owesOffer else { return }
        if model.sheetLeaves {
            guard Self.root()?.presentedViewController == nil else { return lookAgain(model) }
            // It has gone without saying so.
            model.sheetsUp = []
        }
        guard let top = Self.top() else { return lookAgain(model) }
        let free = top.presentingViewController == nil
        if asks {
            // What covers the screen may be asked for and not up yet, and would never come with this one in its
            // way. With nothing presented a second later there is nothing left to cover.
            guard model.covers.isEmpty || free && again else {
                if free { lookAgain(model) }
                return
            }
            self.model = model
            rise(over: top, model: model) { close, measured in
                NeedsYouView(close: close, measured: measured, showing: { [weak self] in self?.shown = $0 })
            }
        } else if free, !model.accountShown {
            rise(over: top, model: model) { close, measured in
                ScrollView {
                    NotificationsOffer(done: close)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { measured($0) }
                }
                .scrollBounceBehavior(.basedOnSize)
                // Swiped away is an answer too.
                .onDisappear { model.offerAnswered() }
            }
        } else {
            lookAgain(model)
        }
    }

    private func rise(
        over top: UIViewController, model: AppModel,
        content: (_ close: @escaping () -> Void, _ measured: @escaping (CGFloat) -> Void) -> some View
    ) {
        shown = nil
        let host = UIHostingController(rootView: AnyView(EmptyView()))
        host.rootView = AnyView(
            content(
                // From below, so that a sheet of this one's own goes with it.
                { [weak host] in host?.presentingViewController?.dismiss(animated: true) },
                { [weak self, weak host] height in
                    self?.height = height
                    host?.sheetPresentationController?.animateChanges {
                        host?.sheetPresentationController?.invalidateDetents()
                    }
                })
                // What waited for this sheet to go comes up now.
                .onDisappear { [weak self] in
                    model.askUp = false
                    model.offerIfNew()
                    self?.lookAgain(model)
                }
                .environment(model)
                .tint(Color.sageText))
        host.view.backgroundColor = UIColor(Color.sheet)
        if let presentation = host.sheetPresentationController {
            presentation.detents = [
                .custom(identifier: .init("ask")) { [weak self] context in
                    min(self?.height ?? 420, context.maximumDetentValue)
                }
            ]
            presentation.prefersGrabberVisible = true
            presentation.preferredCornerRadius = Radius.sheet
            presentation.delegate = self
        }
        top.present(host, animated: true)
        lookAgain(model)
        // Nothing comes up over an alert, and then nothing else is waiting for this sheet to go.
        guard host.presentingViewController != nil else { return }
        sheet = host
        model.askUp = true
    }

    func presentationControllerWillDismiss(_: UIPresentationController) { pulled = shown }

    /// Swiped away, or tapped away above it: the same as "Not now". What the app closes itself doesn't come here.
    /// The others wait for the next time, also those of a computer that isn't connected yet.
    func presentationControllerDidDismiss(_: UIPresentationController) {
        guard let model, let pulled else { return }
        model.putOff(pulled)
        model.leaveUnseen(model.standingAsks.filter { !model.hasCard($0) }.map(\.id))
        self.pulled = nil
    }

    /// The system says nothing when it doesn't bring a sheet up, or takes it down with a screen that was
    /// leaving. So a second later this looks whether it stands, and tries again if not.
    private func lookAgain(_ model: AppModel) {
        looking?.cancel()
        looking = Task { [weak self] in
            guard (try? await Task.sleep(for: .seconds(1))) != nil, let self, !stands else { return }
            model.askUp = false
            update(model: model, active: UIApplication.shared.applicationState == .active, again: true)
        }
    }

    private static func root() -> UIViewController? {
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
        return scene?.keyWindow?.rootViewController
    }

    private static func top() -> UIViewController? {
        var top = root()
        while let next = top?.presentedViewController, !next.isBeingDismissed { top = next }
        return top
    }
}

private struct NeedsYouView: View {
    let close: () -> Void
    let measured: (CGFloat) -> Void
    let showing: (String?) -> Void

    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type
    @State private var shown: OpenAsk?
    /// Somebody else answered what was on screen.
    @State private var faster: String?
    /// Not at an edge: it would be held there, away from the field that somebody writes in.
    @State private var position = ScrollPosition()

    private var queue: [OpenAsk] { model.asksToShow.filter { !model.hasCard($0) } }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.m) {
                if let shown {
                    header(shown)
                    if let faster {
                        Label(faster, systemImage: "checkmark.circle")
                            .font(Type.name)
                            .frame(maxWidth: .infinity, minHeight: 80, alignment: .leading)
                            .accessibilityIdentifier("already-answered")
                    } else {
                        // As it stands now: a dialog's screen changes under its card.
                        let now = model.openAsks.first { $0.id == shown.id } ?? shown
                        VStack(alignment: .leading, spacing: Space.m) {
                            AskCard(
                                open: now, roomy: true, openTerminal: { openSession(now, terminal: true) },
                                toStart: { position.scrollTo(y: 0) })
                            // It counts for good, so a second tap must not reach the next one.
                            Button("Not now") {
                                model.putOff(shown.id)
                                advance()
                            }
                            .buttonStyle(.plainLink)
                            .accessibilityIdentifier("not-now")
                            .settled()
                        }
                        // As in the session: what was written for one must not stand on the next.
                        .id(now.id)
                    }
                }
            }
            .padding(.horizontal, Space.page)
            .padding(.top, Space.l)
            // The next ask begins at its start, wherever the last one was left. Not through `position`: iOS 26
            // doesn't hear it while the keyboard is up.
            .background { InView(wanted: true, place: .start).id(shown?.id) }
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { measured($0 + Space.m) }
        }
        .scrollPosition($position)
        .scrollBounceBehavior(.basedOnSize)
        // Very large text goes on below the screen, with the answers at its end.
        .fadingEdges()
        .scrollIndicatorsFlash(trigger: shown?.id)
        .onAppear { advance() }
        .onChange(of: model.standingAsks.map(\.id)) { _, _ in check() }
        .onChange(of: model.answering) { _, _ in check() }
        // The notification of another one was tapped. That comes first, and this one after it.
        .onChange(of: model.openedAsk) { _, opened in
            if let opened, opened != shown?.id { advance() }
        }
        .onChange(of: shown?.id) { _, id in showing(id) }
    }

    private func header(_ open: OpenAsk) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            // A question is its own headline, and with very large text the first screen is for what is asked.
            if type.isAccessibilitySize {
                count
                place(open)
            } else if case .question = open.ask.what {
                HStack(alignment: .firstTextBaseline) {
                    place(open)
                    Spacer()
                    count
                }
            } else {
                HStack(alignment: .firstTextBaseline) {
                    Text("Needs you").font(Type.askTitle).accessibilityAddTraits(.isHeader)
                    Spacer()
                    count
                }
                place(open)
            }
        }
    }

    /// The one shown is the first of those still waiting.
    @ViewBuilder
    private var count: some View {
        if queue.count > 1 {
            Text("1 of \(queue.count)").font(Type.note).foregroundStyle(.inkThird)
        }
    }

    /// Where it waits, and the way there.
    private func place(_ open: OpenAsk) -> some View {
        Button {
            openSession(open)
        } label: {
            let folder = Words.folder(open.ask.folder, home: open.machine.home)
            Group {
                if type.isAccessibilitySize {
                    // Below each other, so that the folder has a line of its own to stand on.
                    VStack(alignment: .leading, spacing: 0) {
                        Text(open.machine.name)
                        if !folder.isEmpty { Text(folder).asWritten() }
                    }
                    .multilineTextAlignment(.leading)
                } else {
                    Text("\(open.machine.name) · \(folder)").lineLimit(2)
                }
            }
            .font(Type.second)
            .foregroundStyle(.inkSecond)
            .frame(minHeight: 44, alignment: .leading)
        }
        .buttonStyle(PressStyle())
        .accessibilityHint("Opens the session")
    }

    private func openSession(_ open: OpenAsk, terminal: Bool = false) {
        model.putOff(open.id)
        // The others don't come up over the session.
        model.leaveUnseen(queue.map(\.id))
        close()
        if terminal { model.openTerminal(open.ref) } else { model.open(open.ref) }
    }

    private func advance() {
        if let next = queue.first {
            shown = next
        } else {
            close()
        }
    }

    private func check() {
        guard let shown, faster == nil else { return }
        if model.standingAsks.contains(where: { $0.id == shown.id }) { return }
        switch model.answering[shown.id]?.state {
        case .sending, .done: return
        default: break
        }
        // A dialog of the screen ends when the screen goes back to normal, whoever pressed the key.
        if case .inTerminal = shown.ask.what {
            advance()
            return
        }
        // Not what this phone answered itself, on a card or from its lock screen.
        let own = model.withdrawn.contains(shown.id) || model.answeringOutside.contains(shown.id)
        if case .answered(let by, let reply) = model.ended[shown.id], !own {
            faster = "\(by ?? "Somebody at \(shown.machine.name)") already answered: \(reply)"
            Task {
                try? await Task.sleep(for: .seconds(2))
                faster = nil
                advance()
            }
            return
        }
        advance()
    }
}

extension View {
    /// While this is up, "Needs you" doesn't rise: never over a file, a page or a picker. A tapped notification
    /// closes it.
    func holdsBackSheet(_ up: Bool, close: @escaping () -> Void) -> some View {
        modifier(HoldingBack(up: up)).clears(close)
    }

    /// Closes what this has opened over its page when a notification is tapped.
    func clears(_ close: @escaping () -> Void) -> some View { modifier(Clearing(close: close)) }
}

private struct Clearing: ViewModifier {
    let close: () -> Void
    @Environment(AppModel.self) private var model

    func body(content: Content) -> some View {
        content.onChange(of: model.cleared) { _, _ in close() }
    }
}

private struct HoldingBack: ViewModifier {
    let up: Bool
    @Environment(AppModel.self) private var model
    @State private var id = UUID()

    func body(content: Content) -> some View {
        content.onChange(of: up, initial: true) { _, up in
            if up { model.covers.insert(id) } else { model.covers.remove(id) }
        }
    }
}
