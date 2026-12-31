// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// All of a text that is too long for the conversation, on a page of its own.

import SwiftUI

/// All that one agent said to another. Only what is seen is drawn: some hundred paragraphs at once hold up the app.
struct WordsSheet: View {
    let title: String
    let words: String
    /// A link to something on the computer, which opens in the conversation once this is closed.
    @Binding var link: URL?

    @Environment(\.dismiss) private var dismiss
    @State private var blocks: [Markdown.Block]?

    var body: some View {
        TextSheet(title: title, copied: { words }) {
            if let blocks {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: Space.xs) {
                        ForEach(blocks) { MarkdownBlock(block: $0) }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(Space.m)
                    .tint(Color.sageText)
                    .textSelection(.enabled)
                }
            } else {
                QuietLine(text: "Getting the rest", busy: true)
            }
        }
        .environment(\.openURL, OpenURLAction { url in
            if url.opensOutside, url.computerPort == nil { return .systemAction }
            link = url
            dismiss()
            return .handled
        })
        .task(id: words) { [words] in
            // The longest take a moment to read, and the page is moved meanwhile.
            blocks = await Task.detached { Markdown.blocks(words, codeOn: .fill) }.value
        }
    }
}

/// The page of a sheet with nothing but text: its name, a way out and a way to copy it.
struct TextSheet<Content: View>: View {
    let title: String
    /// What there is to copy. Nil until it is here.
    let copied: (() -> String)?
    @ViewBuilder var content: Content

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Group { content }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(Color.ground)
                .navigationTitle(title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Close", systemImage: "xmark") { dismiss() }
                    }
                    ToolbarItem {
                        Button("Copy", systemImage: "doc.on.doc") { UIPasteboard.general.string = copied?() }
                            .disabled(copied == nil)
                    }
                }
        }
    }
}
