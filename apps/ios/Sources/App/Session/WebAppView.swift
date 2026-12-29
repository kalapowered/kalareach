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

    var body: some View {
        NavigationStack {
            Group {
                if let page {
                    WebView(page)
                } else if let failure {
                    VStack(spacing: Space.m) {
                        Text(failure).font(Type.second).foregroundStyle(.inkSecond).multilineTextAlignment(.center)
                        Button("Try again") { Task { await open() } }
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
                    Button("Reload", systemImage: "arrow.clockwise") { _ = page?.reload() }
                        .disabled(page == nil)
                    Spacer()
                    // Safari reaches it too, as long as this screen keeps the port open.
                    Button("Open in Safari", systemImage: "safari") {
                        if let url = page?.url { UIApplication.shared.open(url) }
                    }
                    .disabled(page?.url == nil)
                }
            }
        }
        .task { await open() }
        .onDisappear { app?.stop() }
    }

    private var title: String { page?.title ?? "" }

    private var shownAddress: String {
        let url = URL(string: address)
        let path = page?.url?.path() ?? url?.path() ?? ""
        return "\(url?.host() ?? "localhost"):\(port)\(path == "/" ? "" : path)"
    }

    private func open() async {
        failure = nil
        do {
            let app = try await model.core.openWebApp(machine: machine, port: port)
            self.app = app
            guard var local = URL(string: app.url()) else {
                failure = "That didn't work."
                return
            }
            if let path = URL(string: address)?.path(), path != "/", !path.isEmpty {
                local.append(path: path)
            }
            let page = WebPage(navigationDecider: StayOnTheApp(home: local))
            _ = page.load(URLRequest(url: local))
            self.page = page
        } catch {
            failure = Trouble.words(error)
        }
    }
}

private struct StayOnTheApp: WebPage.NavigationDeciding {
    let home: URL

    func decidePolicy(
        for action: WebPage.NavigationAction, preferences: inout WebPage.NavigationPreferences
    ) async -> WKNavigationActionPolicy {
        // What a page embeds in itself is its own business.
        guard action.target?.isMainFrame != false, let url = action.request.url,
              url.scheme == "http" || url.scheme == "https",
              url.host() != home.host() || url.port != home.port
        else { return .allow }
        await UIApplication.shared.open(url)
        return .cancel
    }
}
