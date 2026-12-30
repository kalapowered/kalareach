// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A web app that runs on the machine, shown here. The core carries its port to this phone while the
// page is open. The view stays on that app: any other page opens in the browser.

import SwiftUI
import WebKit

struct WebAppView: View {
    let machine: String
    let port: UInt16
    /// As the program on the machine printed it, such as "http://localhost:5173".
    let address: String

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var page: WebPage?
    @State private var app: WebApp?
    @State private var failure: String?
    @State private var attempt = 0
    @State private var asked = Asked()

    var body: some View {
        NavigationStack {
            Group {
                if let page {
                    WebView(page)
                } else if let failure {
                    VStack(spacing: Space.m) {
                        Text(failure).font(Type.second).foregroundStyle(.inkSecond).multilineTextAlignment(.center)
                        Button("Try again") { attempt += 1 }
                            .buttonStyle(CapsuleStyle(kind: .quiet, height: 44, wide: false))
                    }
                    .padding(Space.xl)
                } else {
                    QuietLine(text: "Opening", busy: true)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.ground)
            .navigationTitle(title.isEmpty ? shownAddress : title)
            .navigationSubtitle(title.isEmpty ? "" : shownAddress)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
                ToolbarItemGroup(placement: .bottomBar) {
                    Button("Back", systemImage: "chevron.left") {
                        if let previous = page?.backForwardList.backList.last { page?.load(previous) }
                    }
                    .disabled(page?.backForwardList.backList.isEmpty != false)
                    Button("Reload", systemImage: "arrow.clockwise") {
                        asked.loadedAgain = nil
                        _ = page?.reload()
                    }
                    .disabled(page == nil)
                }
            }
        }
        .task(id: attempt) { await open() }
        .task(id: app.map(ObjectIdentifier.init)) { await loadAgainWhenCut() }
        // A page that arrived whole may be loaded again the next time it is cut.
        .onChange(of: page?.isLoading) { if page?.isLoading == false { asked.loadedAgain = nil } }
        .onDisappear { app?.stop() }
    }

    private var title: String { page?.title ?? "" }

    private var shownAddress: String {
        let url = URL(string: address)
        var path = page?.url?.path() ?? url?.path() ?? ""
        // The way in, before it sends the web view on to the page.
        if path.hasPrefix("/.kalareach/") { path = url?.path() ?? "" }
        return "\(url?.host() ?? "localhost"):\(port)\(path == "/" ? "" : path)"
    }

    /// The path with what follows it, as it was printed.
    private var pathAsPrinted: String {
        let url = URL(string: address)
        var path = url?.path(percentEncoded: true) ?? "/"
        if let query = url?.query(percentEncoded: true) { path += "?\(query)" }
        if let fragment = url?.fragment(percentEncoded: true) { path += "#\(fragment)" }
        return path
    }

    /// A page that was loading when the connection broke is loaded again, once.
    private func loadAgainWhenCut() async {
        guard let app else { return }
        while await app.cut() {
            // The screen can show another port by now.
            guard !Task.isCancelled else { return }
            guard let page, page.isLoading, let url = asked.url else { continue }
            let count = asked.count
            var again = false
            if url != asked.loadedAgain { again = await app.back() }
            // Nothing over a page that the person went on to meanwhile.
            guard asked.count == count, !Task.isCancelled else { continue }
            if again {
                asked.loadedAgain = url
                // The shown address with a "#" would only scroll, so it is reloaded. `page.url`
                // can name a page that is still on its way.
                let shown = page.backForwardList.currentItem?.url
                if url.fragment() != nil, shown?.withoutFragment == url.withoutFragment {
                    _ = page.reload()
                } else {
                    _ = page.load(URLRequest(url: url))
                }
            } else {
                self.page = nil
                failure = "The page didn’t finish loading."
                // "Try again" opens another one, and this wait alone would keep the port open.
                app.stop()
            }
        }
    }

    private func open() async {
        failure = nil
        asked = Asked()
        do {
            let app = try await model.core.openWebApp(machine: machine, port: port)
            // The screen can have gone while this waited: then nothing keeps the port open.
            guard !Task.isCancelled else { return app.stop() }
            self.app = app
            guard let local = URL(string: app.url(path: pathAsPrinted)) else {
                failure = "That didn't work."
                return
            }
            var configuration = WebPage.Configuration()
            configuration.websiteDataStore = WebStores.store(of: machine)
            let decider = StayOnTheApp(home: local, asked: asked)
            let page = WebPage(configuration: configuration, navigationDecider: decider)
            _ = page.load(URLRequest(url: local))
            self.page = page
        } catch {
            failure = Trouble.words(error)
        }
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
}

private struct StayOnTheApp: WebPage.NavigationDeciding {
    let home: URL
    let asked: Asked

    func decidePolicy(
        for action: WebPage.NavigationAction, preferences: inout WebPage.NavigationPreferences
    ) async -> WKNavigationActionPolicy {
        // A form is sent once. Android's web view doesn't send it again on Reload either.
        if action.navigationType == .formResubmitted { return .cancel }
        // What a page embeds in itself is its own business.
        guard action.target?.isMainFrame != false, let url = action.request.url else { return .allow }
        guard !["about", "blob", "data"].contains(url.scheme),
              !["http", "https"].contains(url.scheme) || url.host() != home.host() || url.port != home.port
        else {
            if action.target?.isMainFrame == true {
                asked.url = action.request.httpMethod == "GET" ? url : nil
                asked.count += 1
            }
            return .allow
        }
        // Only a tap leaves the app: a page must not open the browser or another app by itself.
        if action.navigationType == .linkActivated, url.opensOutside { await UIApplication.shared.open(url) }
        return .cancel
    }
}
