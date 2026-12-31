// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Files, pictures, web apps and past asks as they sit in a conversation.

import ImageIO
import SwiftUI

struct FileCard: View {
    let machine: String
    let file: FileRef
    /// Said in place of the name where the name is already shown.
    var label: String? = nil

    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type
    @State private var progress: Double?
    @State private var local: URL?
    /// The picture, small: in full, a huge one takes more memory than the app may have.
    @State private var thumbnail: UIImage?
    @State private var shown: URL?
    @State private var failure: String?
    @State private var relay: TransferRelay?
    /// It was tapped, so it opens when it is here.
    @State private var wanted = false

    /// Small pictures come by themselves, so they show where they are talked about.
    private static let shownBySelf: UInt64 = 3_000_000

    private var picture: Bool { file.mime.hasPrefix("image/") }

    var body: some View {
        Button {
            if let local {
                shown = local
            } else if progress == nil {
                fetch(thenShow: true)
            } else {
                wanted = true
                relay?.allowAnySize()
            }
        } label: {
            VStack(alignment: .leading, spacing: 0) {
                if let thumbnail {
                    Image(uiImage: thumbnail)
                        .resizable()
                        .scaledToFill()
                        .frame(maxWidth: .infinity, maxHeight: 200)
                        .clipped()
                        .accessibilityHidden(true)
                }
                HStack(spacing: Space.s) {
                    Image(systemName: symbol)
                        .font(.title3)
                        .foregroundStyle(.sageText)
                        .iconColumn(30)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(label ?? file.name)
                            .font(Type.secondStrong).foregroundStyle(.ink)
                            .lineLimit(type.isAccessibilitySize ? nil : 2).truncationMode(.middle)
                            .asWritten()
                        Text(failure ?? (file.size > 0 ? Words.size(file.size) : "File"))
                            .font(Type.note)
                            .foregroundStyle(failure == nil ? Color.inkThird : Color.danger)
                    }
                    Spacer(minLength: Space.xs)
                    if let progress {
                        ProgressView(value: progress).progressViewStyle(.circular).controlSize(.small)
                    }
                }
                .padding(Space.s)
                .frame(minHeight: 56)
            }
            .background(Color.fill)
            .clipShape(RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.99))
        .shows($shown)
        // Nor does one open that is still on its way.
        .clears { wanted = false }
        .onAppear {
            if picture, local == nil, progress == nil, file.size > 0, file.size <= Self.shownBySelf {
                fetch(thenShow: false)
            }
        }
        .accessibilityLabel("\(picture ? "Picture" : "File") \(file.name)")
        .accessibilityHint("Opens it")
        .accessibilityIdentifier("file-\(file.name)")
        .task(id: local) {
            guard picture, let local else { return }
            thumbnail = await Self.small(local)
        }
    }

    /// No side longer than a card is wide in the phone's own dots.
    @concurrent private nonisolated static func small(_ url: URL) async -> UIImage? {
        let options = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 1300,
        ] as CFDictionary
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options)
        else { return nil }
        return UIImage(cgImage: image)
    }

    private var symbol: String {
        if picture { return "photo" }
        if file.mime == "application/pdf" { return "doc.richtext" }
        if file.mime.hasPrefix("video/") { return "film" }
        if file.mime.hasPrefix("audio/") { return "waveform" }
        return "doc.text"
    }

    private func fetch(thenShow: Bool) {
        guard progress == nil else { return }
        failure = nil
        progress = 0
        wanted = thenShow
        let relay = TransferRelay(limit: thenShow ? .max : Self.shownBySelf) { progress = $0 }
        self.relay = relay
        Task {
            do {
                let path = try await model.core.download(machine: machine, path: file.path, progress: relay)
                let url = URL(fileURLWithPath: path)
                local = url
                if wanted { shown = url }
            } catch {
                // What nobody asked for fails without a word.
                if wanted { failure = Trouble.words(error) }
            }
            wanted = false
            progress = nil
            self.relay = nil
        }
    }
}

struct WebCard: View {
    let machine: String
    let url: String
    let port: UInt16
    let title: String
    let up: Bool

    @Environment(\.dynamicTypeSize) private var type
    @State private var open = false

    var body: some View {
        Button {
            open = true
        } label: {
            HStack(spacing: Space.s) {
                Image(systemName: "globe").font(.title3).foregroundStyle(.sageText).iconColumn(30)
                Beside(alignment: .center) {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(title.isEmpty ? "Web app" : title)
                            .font(Type.secondStrong).foregroundStyle(.ink).lineLimit(2)
                        Text(up ? url : "Not running now")
                            .font(up ? Type.monoSmall : Type.note)
                            .foregroundStyle(.inkThird)
                            .codeSize()
                            // With very large text "Open" goes below it, and the address gets the whole width.
                            .lineLimit(type.isAccessibilitySize ? 3 : 1)
                            .truncationMode(.middle)
                            .frame(idealWidth: type.isAccessibilitySize ? nil : 0, maxWidth: .infinity, alignment: .leading)
                    }
                } second: {
                    if up {
                        Text("Open")
                            .font(Type.noteStrong)
                            .foregroundStyle(.ink)
                            .padding(.horizontal, Space.s)
                            .frame(minHeight: 32)
                            .background(Color.fillStrong, in: Capsule())
                    }
                }
            }
            .padding(Space.s)
            .frame(minHeight: 56)
            .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.99))
        .disabled(!up)
        .fullScreenCover(isPresented: $open) { WebAppView(machine: machine, port: port, address: url) }
        .holdsBackSheet(open) { open = false }
        .accessibilityIdentifier("web-card")
    }
}

/// An ask as it stays in the conversation: what was wanted and what came of it.
struct AskedItem: View {
    let machine: String
    let ask: String
    let title: String
    let detail: String
    let reply: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Image(systemName: symbol)
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(tint)
                    .iconColumn()
                // An answered question has no detail; a permission has what it was asked for.
                Text(detail.isEmpty ? title : Words.wants(title, "Asked to"))
                    .font(Type.secondStrong).foregroundStyle(.ink).lineLimit(3)
            }
            Group {
                if !detail.isEmpty {
                    Text(detail)
                        .font(Type.monoSmall)
                        .codeSize()
                        .foregroundStyle(.inkSecond)
                        .lineLimit(3)
                        .textSelection(.enabled)
                }
                // Under the question, where neither squeezes the other.
                Text(reply ?? "Waiting").font(Type.noteStrong).foregroundStyle(tint)
            }
            .padding(.leading, 28)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    /// "Denied", or "Denied at the computer".
    private var denied: Bool { reply?.hasPrefix("Denied") == true }

    private var symbol: String {
        reply == nil ? "questionmark.circle" : denied ? "xmark.circle" : "checkmark.circle"
    }

    private var tint: Color { reply == nil ? .amberText : denied ? .danger : .ok }
}
