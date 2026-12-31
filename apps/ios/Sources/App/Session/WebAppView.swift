// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A web app that runs on the machine, shown here. The core carries its port to this phone while the
// page is open. The view stays on the machine's localhost: any other page opens in the browser.
// Another port that the page goes to is opened through a door of its own; one that it only asks for
// is blocked (PhonePorts) and offered.

import SwiftUI
import WebKit

struct WebAppView: View {
    let machine: String
    let port: UInt16
    /// As the program on the machine printed it, such as "http://localhost:5173".
    let address: String

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduce
    /// The port in front, and how many pages its history had before this visit to it.
    @State private var front: Door?
    @State private var floor = 0
    /// Where Back goes once the page in front has none of its own left: the doors that it came
    /// through, each still open.
    @State private var trail: [Visit] = []
    /// The way to another port that is under way: a newer one, Back and Close end it.
    @State private var going: Task<Void, Never>?
    @State private var failure: String?
    @State private var attempt = 0
    @State private var notice: Notice?

    /// What is said over the page: a port that it asks for, or why that one can't be opened.
    private enum Notice: Equatable {
        case asks(UInt16)
        /// Something on this phone holds the page's own port, so the door has another one, and what
        /// the page asks for under the computer's port number is blocked.
        case taken(UInt16)
        case trouble(String)
    }

    /// One door as it was left, to come back to.
    private struct Visit {
        let door: Door
        let item: WebPage.BackForwardList.Item?
        let floor: Int
    }

    private static let noHttps = "This phone can't open https pages on localhost."

    private var canGoBack: Bool { (front?.page.backForwardList.backList.count ?? 0) > floor || !trail.isEmpty }

    var body: some View {
        NavigationStack {
            Group {
                if let front {
                    // A link's preview would load it in a view that blocks nothing.
                    WebView(front.page).webViewLinkPreviews(.disabled).id(ObjectIdentifier(front))
                        .overlay {
                            // White until the first page arrives, which can take seconds.
                            if front.page.isLoading, front.page.backForwardList.currentItem == nil { opening }
                        }
                } else if let failure {
                    VStack(spacing: Space.m) {
                        Text(failure).font(Type.second).foregroundStyle(.inkSecond).multilineTextAlignment(.center)
                        Button("Try again") { attempt += 1 }
                            .buttonStyle(CapsuleStyle(kind: .quiet, height: 44, wide: false))
                    }
                    .padding(Space.xl)
                } else {
                    opening
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.ground)
            .safeAreaInset(edge: .top, spacing: 0) { noticeLine }
            .navigationTitle(title.isEmpty ? shownAddress : title)
            .navigationSubtitle(title.isEmpty ? "" : shownAddress)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
                ToolbarItemGroup(placement: .bottomBar) {
                    Button("Back", systemImage: "chevron.left", action: back)
                        .disabled(!canGoBack)
                    Button("Reload", systemImage: "arrow.clockwise") {
                        front?.asked.loadedAgain = nil
                        _ = front?.page.reload()
                    }
                    .disabled(front == nil)
                }
            }
        }
        .task(id: attempt) { await open() }
        .onChange(of: front?.page.isLoading) {
            // A page that arrived whole may be loaded again the next time it is cut.
            if front?.page.isLoading == false { front?.asked.loadedAgain = nil } else { notice = nil }
        }
        .onDisappear { close() }
    }

    private var opening: some View {
        QuietLine(text: "Opening", busy: true)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.ground)
    }

    private var noticeLine: some View {
        ZStack {
            if let notice {
                Button {
                    guard case .asks(let port) = notice, let there = URL(string: "http://localhost:\(port)/")
                    else { return self.notice = nil }
                    follow(there)
                } label: {
                    Text(words(notice))
                        .font(Type.noteStrong)
                        .foregroundStyle(.ink)
                        .multilineTextAlignment(.leading)
                        .frame(maxWidth: .infinity, minHeight: 28, alignment: .leading)
                        .padding(.horizontal, Space.m)
                        .padding(.vertical, Space.s)
                        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
                        .padding(.horizontal, Space.m)
                        .padding(.bottom, Space.xxs)
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("page-asks")
                .transition(reduce ? .opacity : .move(edge: .top).combined(with: .opacity))
            }
        }
        .animation(Motion.either(Motion.quick, reduce: reduce), value: notice)
    }

    private func words(_ notice: Notice) -> String {
        switch notice {
        case .asks(let port): "This page asks for localhost:\(String(port)) as well. Tap to open it."
        case .taken(let port):
            "Another app on this phone uses port \(String(port)), so part of this page can't load. Close that app, then open this again."
        case .trouble(let words): words
        }
    }

    private var title: String { front?.page.title ?? "" }

    private var shownAddress: String {
        var path = front?.page.url?.path() ?? URL(string: address)?.path() ?? ""
        // The way in, before it sends the web view on to the page.
        if path.hasPrefix("/.kalareach/") { path = front?.first.path() ?? "" }
        return "\(front?.first.host() ?? "localhost"):\(front?.port ?? port)\(path == "/" ? "" : path)"
    }

    private func open() async {
        close()
        failure = nil
        do {
            front = try await door(port, showing: URL(string: address) ?? URL(string: "http://localhost/")!)
        } catch {
            failure = Trouble.words(error)
        }
    }

    private func close() {
        going?.cancel()
        front?.close()
        trail.forEach { $0.door.close() }
        front = nil
        floor = 0
        trail = []
        notice = nil
    }

    /// Opens the computer's `port` on this phone, with a page at `first` that reaches no other.
    private func door(_ port: UInt16, showing first: URL) async throws -> Door {
        let app = try await model.core.openWebApp(machine: machine, port: port)
        do {
            // The screen can have gone while this waited: then nothing keeps the port open.
            try Task.checkCancellation()
            guard let home = URL(string: app.url(path: first.pathAndAfter)),
                let rules = try await WKContentRuleListStore.default().compileContentRuleList(
                    forIdentifier: "phone-ports-\(home.portOrDefault)",
                    encodedContentRuleList: PhonePorts.rules(open: [home.portOrDefault]))
            else { throw Trouble.Here(text: "That didn't work.") }
            try Task.checkCancellation()
            var configuration = WebPage.Configuration()
            configuration.websiteDataStore = WebStores.store(of: machine)
            let content = configuration.userContentController
            content.add(rules)
            content.add(
                PageAsks(door: home.portOrDefault) { named, secure in
                    // Only what the page in front asks for, and the script leaves out the door's own.
                    guard front?.port == port else { return }
                    // That part of the page can't load at all matters more than what else it asks for,
                    // and a port that can be opened more than one that can't.
                    if case .taken = notice { return }
                    if secure, case .asks = notice { return }
                    notice = secure ? .trouble(Self.noHttps) : named == port ? .taken(port) : .asks(named)
                }, name: "asked")
            content.addUserScript(
                WKUserScript(source: PhonePorts.script, injectionTime: .atDocumentStart, forMainFrameOnly: false))
            let asked = Asked()
            let decider = StayOnTheMachine(home: home, asked: asked) { there, only in
                // A page that was left behind takes the screen nowhere.
                guard front?.port == port else { return }
                if there.scheme == "https" {
                    notice = .trouble(Self.noHttps)
                } else if only {
                    follow(there)
                } else {
                    notice = .asks(there.portOrDefault)
                }
            }
            let page = WebPage(configuration: configuration, navigationDecider: decider)
            _ = page.load(URLRequest(url: home))
            let door = Door(
                port: port, first: first, home: home, app: app, page: page, asked: asked, content: content)
            // One wait for each door, until it is closed.
            Task { await watch(door) }
            return door
        } catch {
            app.stop()
            throw error
        }
    }

    private func follow(_ address: URL) {
        going?.cancel()
        going = Task { await show(address) }
    }

    /// Shows the computer's `address`, through the door that has its port or through a new one.
    private func show(_ address: URL) async {
        let port = address.portOrDefault
        let open = front?.port == port ? front : trail.last { $0.door.port == port }?.door
        let from = front
        let pages = from?.asked.count
        do {
            let there: Door
            if let open { there = open } else { there = try await door(port, showing: address) }
            // A newer one, Back or Close has come meanwhile, or the page went on.
            guard !Task.isCancelled, front === from, from?.asked.count == pages else {
                if open == nil { there.close() }
                return
            }
            let history = there.page.backForwardList
            if there !== front {
                if let front {
                    trail.append(Visit(door: front, item: front.page.backForwardList.currentItem, floor: floor))
                }
                front = there
                floor = open == nil ? 0 : history.backList.count + 1
            }
            if open != nil { _ = there.page.load(URLRequest(url: address.moved(to: there.home))) }
            notice = nil
        } catch {
            if !Task.isCancelled { notice = .trouble(Trouble.words(error)) }
        }
    }

    private func back() {
        going?.cancel()
        if let front, front.page.backForwardList.backList.count > floor,
            let previous = front.page.backForwardList.backList.last
        {
            _ = front.page.load(previous)
        } else if let visit = trail.popLast() {
            let left = front
            front = visit.door
            floor = visit.floor
            if let item = visit.item, item.id != visit.door.page.backForwardList.currentItem?.id {
                _ = visit.door.page.load(item)
            }
            if left !== visit.door, !trail.contains(where: { $0.door === left }) { left?.close() }
            notice = nil
        }
    }

    /// A page that was loading when the connection broke is loaded again, once.
    private func watch(_ door: Door) async {
        while await door.app.cut() {
            let page = door.page
            guard front === door, page.isLoading, let url = door.asked.url else { continue }
            let count = door.asked.count
            var again = false
            if url != door.asked.loadedAgain { again = await door.app.back() }
            // Nothing over a page that the person went on to meanwhile.
            guard front === door, door.asked.count == count else { continue }
            if again {
                door.asked.loadedAgain = url
                // The shown address with a "#" would only scroll, so it is reloaded. `page.url`
                // can name a page that is still on its way.
                let shown = page.backForwardList.currentItem?.url
                if url.fragment() != nil, shown?.withoutFragment == url.withoutFragment {
                    _ = page.reload()
                } else {
                    _ = page.load(URLRequest(url: url))
                }
            } else {
                // "Try again" opens another one, and this wait alone would keep the port open.
                close()
                failure = "The page didn't finish loading."
            }
        }
        // The core closed the door, and not this screen: something else on the phone has its port.
        guard !door.closed else { return }
        if front === door {
            close()
            failure = "Another app on this phone took the port this page used."
        } else {
            trail.removeAll { $0.door === door }
            door.close()
        }
    }
}

/// One port of the computer, and the page that shows it.
@MainActor private final class Door {
    let port: UInt16
    /// The computer's address that was first shown through it, and the door's own on this phone.
    let first: URL
    let home: URL
    let app: WebApp
    let page: WebPage
    let asked: Asked
    private(set) var closed = false
    private let content: WKUserContentController

    init(
        port: UInt16, first: URL, home: URL, app: WebApp, page: WebPage, asked: Asked,
        content: WKUserContentController
    ) {
        self.port = port
        self.first = first
        self.home = home
        self.app = app
        self.page = page
        self.asked = asked
        self.content = content
    }

    func close() {
        guard !closed else { return }
        closed = true
        // It holds the page's way back to the screen, which would keep both.
        content.removeAllScriptMessageHandlers()
        _ = page.load(URLRequest(url: URL(string: "about:blank")!))
        // The core keeps the port a little longer: what the page still sends as it goes ends there.
        app.stop()
    }
}

/// Hears the ports that a page asks for (PhonePorts.script).
private final class PageAsks: NSObject, WKScriptMessageHandler {
    private let door: UInt16
    private let heard: @MainActor (UInt16, Bool) -> Void

    init(door: UInt16, _ heard: @escaping @MainActor (UInt16, Bool) -> Void) {
        self.door = door
        self.heard = heard
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        // A frame from elsewhere has nothing to say here.
        let origin = message.frameInfo.securityOrigin
        guard origin.host == "localhost", (origin.port == 0 ? 80 : origin.port) == Int(door) else { return }
        let body = message.body as? [String: Any]
        guard let port = (body?["port"] as? Int).flatMap({ UInt16(exactly: $0) }), port > 0 else { return }
        heard(port, body?["secure"] as? Bool == true)
    }
}

/// What the web view last asked for as its page.
@MainActor private final class Asked {
    /// Nothing when it sent a form, which must not be sent twice.
    var url: URL?
    /// How many pages it has asked for.
    var count = 0
    var loadedAgain: URL?
}

private extension URL {
    var withoutFragment: Substring { absoluteString.prefix { $0 != "#" } }

    var portOrDefault: UInt16 { port.flatMap { UInt16(exactly: $0) } ?? (scheme == "https" ? 443 : 80) }

    /// The path with what follows it, as it was written.
    var pathAndAfter: String {
        var path = path(percentEncoded: true)
        if let query = query(percentEncoded: true) { path += "?\(query)" }
        if let fragment = fragment(percentEncoded: true) { path += "#\(fragment)" }
        return path.isEmpty ? "/" : path
    }

    /// The same address at `home`, a door on this phone.
    func moved(to home: URL) -> URL {
        var parts = URLComponents(url: self, resolvingAgainstBaseURL: false)
        parts?.scheme = home.scheme
        parts?.host = home.host()
        parts?.port = home.port
        return parts?.url ?? home
    }
}

private struct StayOnTheMachine: WebPage.NavigationDeciding {
    /// The door's address on this phone.
    let home: URL
    let asked: Asked
    /// The page goes to another of this phone's names: the computer's, to be shown when it was only
    /// asked for (the second word), and offered when a form was to be sent there.
    let other: @MainActor (URL, Bool) -> Void

    func decidePolicy(
        for action: WebPage.NavigationAction, preferences: inout WebPage.NavigationPreferences
    ) async -> WKNavigationActionPolicy {
        // A form is sent once. Android's web view doesn't send it again on Reload either.
        if action.navigationType == .formResubmitted { return .cancel }
        // What a page embeds in itself is its own business.
        guard action.target?.isMainFrame != false, let url = action.request.url else { return .allow }
        let web = ["http", "https"].contains(url.scheme)
        let here = url.scheme == home.scheme && url.host() == home.host() && url.portOrDefault == home.portOrDefault
        if ["about", "blob", "data"].contains(url.scheme) || here {
            if action.target?.isMainFrame == true {
                asked.url = action.request.httpMethod == "GET" ? url : nil
                asked.count += 1
            }
            return .allow
        }
        if web, PhonePorts.isPhone(url.host() ?? "") {
            other(url, action.request.httpMethod == "GET")
        } else if action.navigationType == .linkActivated, url.opensOutside {
            // Only a tap leaves the app: a page must not open the browser or another app by itself.
            await UIApplication.shared.open(url)
        }
        return .cancel
    }
}
