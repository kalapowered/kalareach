// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A web page that a program wrote, as it looks. Quick Look can take seconds to draw one on a busy
// phone and shows plain white meanwhile: here the name is up at once, and it says when the page is
// still coming.

import SwiftUI
import WebKit

struct FilePreview: View {
    let url: URL
    let name: String

    @Environment(\.dismiss) private var dismiss
    @State private var page: WebPage?
    @State private var unread = false
    /// Long enough for a quick page to be there without a flash of a spinner first.
    @State private var slow = false

    private var coming: Bool { !unread && page?.isLoading != false }

    var body: some View {
        NavigationStack {
            ZStack {
                if let page {
                    WebView(page).opacity(page.isLoading ? 0 : 1)
                }
                if unread {
                    Text("That file couldn't be read.").font(Type.second).foregroundStyle(.inkSecond)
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
        .task { load() }
    }

    private func load() {
        guard let data = try? Data(contentsOf: url), let blank = URL(string: "about:blank") else {
            unread = true
            return
        }
        var configuration = WebPage.Configuration()
        // A file is shown, not run.
        configuration.defaultNavigationPreferences.allowsContentJavaScript = false
        let page = WebPage(configuration: configuration, navigationDecider: LinksLeave())
        _ = page.load(data, mimeType: "text/html", characterEncoding: .utf8, baseURL: blank)
        self.page = page
    }
}

private struct LinksLeave: WebPage.NavigationDeciding {
    func decidePolicy(
        for action: WebPage.NavigationAction, preferences: inout WebPage.NavigationPreferences
    ) async -> WKNavigationActionPolicy {
        guard action.navigationType == .linkActivated, let url = action.request.url, url.opensOutside else {
            return .allow
        }
        await UIApplication.shared.open(url)
        return .cancel
    }
}
