// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Getting a picture or a file from wherever it is into a copy of our own, ready to send.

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

    /// Agents read JPEG and PNG; a HEIC photo becomes a JPEG.
    static func picture(_ data: Data, type: UTType?, name: String) -> URL? {
        var data = data
        var ext = type?.preferredFilenameExtension ?? "jpg"
        if type?.conforms(to: .heic) == true || type?.conforms(to: .heif) == true,
           let jpeg = UIImage(data: data)?.jpegData(compressionQuality: 0.9) {
            data = jpeg
            ext = "jpg"
        }
        let url = place("\(name).\(ext)")
        do { try data.write(to: url) } catch { return nil }
        return url
    }

    @MainActor
    static func take(_ providers: [NSItemProvider], into store: ConversationStore) {
        for provider in providers {
            let types = provider.registeredContentTypes
            let type = types.first { $0.conforms(to: .image) } ?? types.first { $0.conforms(to: .data) } ?? .data
            let suggested = provider.suggestedName
            provider.loadFileRepresentation(forTypeIdentifier: type.identifier) { source, _ in
                guard let source else { return }
                let name: String
                if let suggested, !suggested.isEmpty {
                    name = (suggested as NSString).pathExtension.isEmpty
                        ? "\(suggested).\(source.pathExtension)" : suggested
                } else {
                    name = type.conforms(to: .image) ? "pasted.\(source.pathExtension)" : source.lastPathComponent
                }
                let copy = Attach.place(name)
                // The file is only there until this closure returns.
                guard (try? FileManager.default.copyItem(at: source, to: copy)) != nil else { return }
                onMain { store.attach(copy, name: name) }
            }
        }
    }

    @MainActor
    static func take(files: [URL], into store: ConversationStore) {
        for file in files {
            let scoped = file.startAccessingSecurityScopedResource()
            defer { if scoped { file.stopAccessingSecurityScopedResource() } }
            let copy = place(file.lastPathComponent)
            if (try? FileManager.default.copyItem(at: file, to: copy)) != nil {
                store.attach(copy, name: file.lastPathComponent)
            }
        }
    }

    @MainActor
    static func take(photos: [PhotosPickerItem], into store: ConversationStore) {
        for item in photos {
            Task {
                let type = item.supportedContentTypes.first
                guard let data = try? await item.loadTransferable(type: Data.self),
                      let url = picture(data, type: type, name: "photo") else { return }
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
