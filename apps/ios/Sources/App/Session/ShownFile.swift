// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A file that has come from the computer, shown the way its kind is read: a web page in a view of its
// own, anything else in Quick Look. Cards and links in replies show a file the same way.

import QuickLook
import SwiftUI
import UniformTypeIdentifiers

extension View {
    func shows(_ file: Binding<URL?>) -> some View { modifier(Showing(file: file)) }
}

private struct Showing: ViewModifier {
    @Binding var file: URL?

    func body(content: Content) -> some View {
        content
            .holdsBackSheet(file != nil) { file = nil }
            .quickLookPreview(Binding(get: { file.flatMap { isPage($0) ? nil : $0 } }, set: { file = $0 }))
            .fullScreenCover(isPresented: Binding(get: { file.map(isPage) ?? false }, set: { if !$0 { file = nil } })) {
                if let file { FilePreview(url: file, name: file.lastPathComponent) }
            }
    }

    private func isPage(_ url: URL) -> Bool {
        UTType(filenameExtension: url.pathExtension)?.conforms(to: .html) == true
    }
}

/// Fetches the file that a link in a reply names, and shows it. One that doesn't come says why.
struct LinkedFile: ViewModifier {
    let machine: String
    /// The path asked for. Nil again when it has come, or hasn't, or to stop asking.
    @Binding var path: String?
    /// How much of it is here, from 0 to 1.
    @Binding var done: Double

    @Environment(AppModel.self) private var model
    @State private var shown: URL?

    func body(content: Content) -> some View {
        content
            .task(id: path) {
                guard let path else { return }
                done = 0
                let progress = TransferRelay { done = $0 }
                do {
                    // "Cancel", or leaving the session, ends the download and not only the wait.
                    let local = try await withTaskCancellationHandler {
                        try await model.core.download(machine: machine, path: path, progress: progress)
                    } onCancel: {
                        progress.stop()
                    }
                    if self.path == path { shown = URL(fileURLWithPath: local) }
                } catch {
                    if !Task.isCancelled { model.problem = Trouble.words(error) }
                }
                // Cancelled, the path is already nil or another one.
                if !Task.isCancelled { self.path = nil }
            }
            .shows($shown)
            // One that is still on its way would open over what the tap has led to.
            .clears { path = nil }
    }
}
