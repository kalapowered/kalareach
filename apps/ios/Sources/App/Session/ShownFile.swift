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
            .holdsBackSheet(file != nil)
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
    /// The path asked for. Nil again when it has come, or hasn't.
    @Binding var path: String?

    @Environment(AppModel.self) private var model
    @State private var shown: URL?

    func body(content: Content) -> some View {
        content
            .task(id: path) {
                guard let path else { return }
                do {
                    let progress = TransferRelay(limit: .max) { _ in }
                    let local = try await model.core.download(machine: machine, path: path, progress: progress)
                    shown = URL(fileURLWithPath: local)
                } catch {
                    if !Task.isCancelled { model.problem = Trouble.words(error) }
                }
                self.path = nil
            }
            .shows($shown)
    }
}
