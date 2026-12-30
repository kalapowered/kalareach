// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A web page that a program wrote, as it looks. Quick Look can take seconds to draw one on a busy
// phone and shows plain white meanwhile: here the name is up at once, and it says when the page is
// still coming. It fetches nothing, so that nobody learns that it was opened.

import SwiftUI
import WebKit

struct FilePreview: View {
    let url: URL
    let name: String

    @Environment(\.dismiss) private var dismiss
    @State private var page: WebPage?
    /// Why the page isn't shown, if it isn't.
    @State private var unread: String?
    /// Long enough for a quick page to be there without a flash of a spinner first.
    @State private var slow = false

    private var coming: Bool { unread == nil && page?.isLoading != false }

    var body: some View {
        NavigationStack {
            ZStack {
                if let page {
                    WebView(page).opacity(page.isLoading ? 0 : 1)
                }
                if let unread {
                    Text(unread).font(Type.second).foregroundStyle(.inkSecond).padding(Space.page)
                } else if coming, slow {
                    VStack(spacing: Space.s) {
                        ProgressView()
                        Text(name).font(Type.second).foregroundStyle(.inkSecond)
                    }
                    .accessibilityIdentifier("page-coming")
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .navigationTitle(name)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
                ToolbarItem(placement: .primaryAction) {
                    ShareLink(item: url)
                }
            }
        }
        .task {
            try? await Task.sleep(for: .milliseconds(300))
            slow = true
        }
        .task { await load() }
    }

    /// More than any report that a person reads, and little enough to draw at once.
    private static let most = 8_000_000

    /// Read and made safe off the main thread, which a big page would otherwise hold.
    @concurrent private nonisolated static func read(_ url: URL) async -> Data? {
        (try? Data(contentsOf: url)).map(Shut.page)
    }

    private func load() async {
        let size = (try? url.resourceValues(forKeys: [.fileSizeKey]))?.fileSize ?? 0
        if size > Self.most {
            unread = "This page is too big to show here. Share it to open it in another app."
            return
        }
        // Without the rules the page is not shown at all.
        guard let html = await Self.read(url), let blank = URL(string: "about:blank"),
              let rules = await Shut.rules()
        else {
            unread = "This file couldn't be read."
            return
        }
        var configuration = WebPage.Configuration()
        // A file is shown, not run.
        configuration.defaultNavigationPreferences.allowsContentJavaScript = false
        configuration.userContentController.add(rules)
        let page = WebPage(configuration: configuration, navigationDecider: LinksLeave())
        _ = page.load(html, mimeType: "text/html", characterEncoding: .utf8, baseURL: blank)
        self.page = page
    }
}

/// Only what is written into the page itself is drawn.
private enum Shut {
    /// Stops every load of what the page names.
    @MainActor
    static func rules() async -> WKContentRuleList? {
        try? await WKContentRuleListStore.default().compileContentRuleList(
            forIdentifier: "file-page",
            encodedContentRuleList: """
                [{"trigger":{"url-filter":".*"},"action":{"type":"block"}},
                 {"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}},
                 {"trigger":{"url-filter":"^about:"},"action":{"type":"ignore-previous-rules"}}]
                """)
    }

    /// A rule stops loads, not a connection made ahead: a `<link>` stops meaning anything.
    nonisolated static func page(_ data: Data) -> Data {
        // Windows PowerShell writes UTF-16, and says so only with its first two bytes.
        let wide = data.starts(with: [0xFF, 0xFE]) || data.starts(with: [0xFE, 0xFF])
        let html = (wide ? String(data: data, encoding: .utf16) : nil) ?? String(decoding: data, as: UTF8.self)
        return Data(html.replacing(/<(\/?)(?=link(?![a-z-]))/.ignoresCase()) { "<\($0.1)x-" }.utf8)
    }
}

private struct LinksLeave: WebPage.NavigationDeciding {
    func decidePolicy(
        for action: WebPage.NavigationAction, preferences: inout WebPage.NavigationPreferences
    ) async -> WKNavigationActionPolicy {
        guard let url = action.request.url else { return .cancel }
        // The page itself and places within it. Where the page would send itself is not followed.
        if url.scheme == "about" || url.scheme == "data" { return .allow }
        if action.navigationType == .linkActivated, url.opensOutside { await UIApplication.shared.open(url) }
        return .cancel
    }
}
