// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Getting a picture or a file from wherever it is into a copy of our own, ready to send.

import ImageIO
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

enum Attach {
    /// Copies go under tmp, each in its own folder so that names never collide.
    static func place(_ name: String) -> URL {
        let folder = URL.temporaryDirectory.appending(path: "attach/\(UUID().uuidString)", directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return folder.appending(path: name)
    }

    /// Our copy isn't needed any more. Only one that stands where copies are put goes.
    static func discard(_ copy: URL) {
        let folder = copy.deletingLastPathComponent()
        guard folder.deletingLastPathComponent().lastPathComponent == "attach" else { return }
        try? FileManager.default.removeItem(at: folder)
    }

    /// Copies that an earlier run of the app left: nothing names them any more.
    static func discardAll() {
        try? FileManager.default.removeItem(at: URL.temporaryDirectory.appending(path: "attach"))
    }

    static let unread = "That couldn't be read, so it isn't attached."

    /// A photo goes as a JPEG with nothing in it about where or when it was taken. A screenshot or a
    /// GIF goes as it is.
    static func picture(_ data: Data, type: UTType?, name: String) -> URL? {
        var data = data
        var ext = type?.preferredFilenameExtension ?? "jpg"
        if type == nil || isPhoto(type) {
            guard let jpeg = bare(data) else { return nil }
            data = jpeg
            ext = "jpg"
        }
        let url = place("\(name).\(ext)")
        do { try data.write(to: url) } catch { return nil }
        return url
    }

    /// The kinds that a camera makes.
    private static func isPhoto(_ type: UTType?) -> Bool {
        [UTType.jpeg, .heic, .heif, .webP, .tiff, .rawImage].contains { type?.conforms(to: $0) == true }
    }

    /// The picture alone: upright, its longer side at most 2560, which is more than an agent looks at.
    private static func bare(_ data: Data) -> Data? {
        let wanted = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 2560,
        ] as CFDictionary
        let out = NSMutableData()
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, wanted),
              let jpeg = CGImageDestinationCreateWithData(out, UTType.jpeg.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(jpeg, image, [kCGImageDestinationLossyCompressionQuality: 0.9] as CFDictionary)
        return CGImageDestinationFinalize(jpeg) ? out as Data : nil
    }

    /// What was pasted may take a moment to read. Until it is in the bar, nothing is sent without it.
    @MainActor
    static func take(
        _ providers: [NSItemProvider], into store: ConversationStore, failed: @escaping @MainActor (String) -> Void
    ) {
        for provider in providers {
            let id = UUID()
            store.coming.append(id)
            let arrived: @Sendable (URL?) -> Void = { copy in
                onMain {
                    // Taken out of the bar while it came.
                    guard store.coming.contains(id) else {
                        if let copy { discard(copy) }
                        return
                    }
                    store.coming.removeAll { $0 == id }
                    guard let copy else { return failed(unread) }
                    store.attach(copy, name: copy.lastPathComponent)
                }
            }
            let types = provider.registeredContentTypes
            let type = types.first { $0.conforms(to: .image) } ?? types.first { $0.conforms(to: .data) } ?? .data
            let suggested = provider.suggestedName
            provider.loadFileRepresentation(forTypeIdentifier: type.identifier) { source, _ in
                guard let source else { return arrived(nil) }
                let name: String
                if let suggested, !suggested.isEmpty {
                    name = (suggested as NSString).pathExtension.isEmpty
                        ? "\(suggested).\(source.pathExtension)" : suggested
                } else {
                    name = type.conforms(to: .image) ? "pasted.\(source.pathExtension)" : source.lastPathComponent
                }
                // The file is only there until this closure returns. A pasted photo is still a photo.
                if isPhoto(type) {
                    let plain = (name as NSString).deletingPathExtension
                    return arrived((try? Data(contentsOf: source)).flatMap { picture($0, type: type, name: plain) })
                }
                let copy = Attach.place(name)
                arrived((try? FileManager.default.copyItem(at: source, to: copy)) != nil ? copy : nil)
            }
        }
    }

    @MainActor
    static func take(files: [URL], into store: ConversationStore, failed: (String) -> Void) {
        for file in files {
            let scoped = file.startAccessingSecurityScopedResource()
            defer { if scoped { file.stopAccessingSecurityScopedResource() } }
            let copy = place(file.lastPathComponent)
            if (try? FileManager.default.copyItem(at: file, to: copy)) != nil {
                store.attach(copy, name: file.lastPathComponent)
            } else {
                failed(unread)
            }
        }
    }

    /// A photo may have to come from iCloud first. Until it is in the bar, nothing is sent without it.
    @MainActor
    static func take(
        photos: [PhotosPickerItem], into store: ConversationStore, failed: @escaping @MainActor (String) -> Void
    ) {
        for item in photos {
            let id = UUID()
            store.coming.append(id)
            Task {
                let type = item.supportedContentTypes.first
                let data = try? await item.loadTransferable(type: Data.self)
                // Taken out of the bar while it came.
                guard store.coming.contains(id) else { return }
                store.coming.removeAll { $0 == id }
                guard let data, let url = picture(data, type: type, name: "photo") else { return failed(unread) }
                store.attach(url, name: url.lastPathComponent)
            }
        }
    }
}

/// The system camera, for a picture of a screen, a whiteboard or an error.
struct CameraPicker: UIViewControllerRepresentable {
    let taken: (UIImage) -> Void
    @Environment(\.dismiss) private var dismiss

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ picker: UIImagePickerController, context: Context) {}

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let parent: CameraPicker
        init(_ parent: CameraPicker) { self.parent = parent }

        func imagePickerController(
            _ picker: UIImagePickerController, didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
        ) {
            if let image = info[.originalImage] as? UIImage { parent.taken(image) }
            parent.dismiss()
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) { parent.dismiss() }
    }
}
