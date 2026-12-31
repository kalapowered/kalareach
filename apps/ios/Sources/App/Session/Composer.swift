// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The bar: what to say or type, what is attached, and sending it. While an agent works and there is
// text, one button becomes two.

import PhotosUI
import SwiftUI

struct Composer: View {
    let store: ConversationStore
    let session: Session?
    /// False while the program is still starting: what is sent then would answer its first question.
    let ready: Bool
    /// The program's screen isn't there to be seen, so nothing is sent to it.
    let waiting: Bool
    @Binding var focused: Bool
    /// What stops the work, while the row above with its Stop has made way for the field.
    var stops: Commands? = nil

    @Environment(AppModel.self) private var model
    @State private var cursor = 0
    @State private var photos: [PhotosPickerItem] = []
    @State private var choosingPhotos = false
    @State private var takingPhoto = false
    @State private var choosingFiles = false

    private var agent: Bool { session?.isAgent == true }
    /// Words are tied to the program they were written over also while the screen is awaited. Only
    /// sending waits for it.
    private var open: Bool { ready && !waiting }
    /// The program works and takes more text, so "queue" and "now" both mean something.
    private var twoButtons: Bool { session?.canQueue == true && store.canSend && open }

    private var placeholder: String {
        guard let session else { return "Message" }
        if session.isAgent { return "Message \(session.displayName)" }
        if waiting { return "Waiting for the screen" }
        // While a program has the screen or a command runs, what is typed goes to it.
        if let screen = store.screen {
            return "Type into \(screen.title.isEmpty ? session.displayName : screen.title)"
        }
        if case .working = session.state { return "Type into \(session.displayName)" }
        return "Type a command"
    }

    var body: some View {
        @Bindable var store = store
        VStack(spacing: Space.xs) {
            if let offer = fileOffer { offerRow(offer) }
            if !store.files.isEmpty || !store.coming.isEmpty { chips }
            HStack(alignment: .bottom, spacing: Space.xs) {
                VStack(spacing: 0) {
                    if let stops { stopButton(stops) }
                    addMenu
                }
                HStack(alignment: .bottom, spacing: Space.xxs) {
                    MessageField(
                        text: $store.draft, cursor: $cursor, focused: $focused, placeholder: placeholder,
                        mono: !agent, pasted: { Attach.take($0, into: store) { model.problem = $0 } })
                    if !twoButtons { sendButton }
                }
                .padding(.leading, Space.m)
                .padding(.trailing, twoButtons ? Space.m : 2)
                .frame(minHeight: 44)
                .background(Color.surface, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 22, style: .continuous).strokeBorder(Color.line, lineWidth: 0.66)
                }
            }
            if twoButtons {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: Space.xs) { sends(wide: true, alike: true) }
                    HStack(spacing: Space.xs) { sends(wide: false) }
                    VStack(spacing: Space.xs) { sends(wide: true) }
                }
                .barSize()
            }
        }
        .padding(.horizontal, Space.s)
        .holdsBackSheet(choosingPhotos || choosingFiles || takingPhoto) {
            (choosingPhotos, choosingFiles, takingPhoto) = (false, false, false)
        }
        .photosPicker(isPresented: $choosingPhotos, selection: $photos, maxSelectionCount: 8, matching: .images)
        // Text that was set from outside, such as a draft coming back, has the cursor at its end.
        .onAppear { cursor = (store.draft as NSString).length }
        .onChange(of: [store.draft.isEmpty, store.files.isEmpty, ready, session?.isAgent == true], initial: true) { _, _ in
            store.noteDraft(over: session, awaiting: model.awaitedName(store.ref))
        }
        .onChange(of: photos) { _, new in
            guard !new.isEmpty else { return }
            Attach.take(photos: new, into: store) { model.problem = $0 }
            photos = []
        }
        .fileImporter(isPresented: $choosingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            if case .success(let urls) = result { Attach.take(files: urls, into: store) { model.problem = $0 } }
        }
        .fullScreenCover(isPresented: $takingPhoto) {
            CameraPicker { image in
                if let data = image.jpegData(compressionQuality: 0.9),
                   let url = Attach.picture(data, type: .jpeg, name: "photo") {
                    store.attach(url, name: url.lastPathComponent)
                } else {
                    model.problem = Attach.unread
                }
            }
            .ignoresSafeArea()
        }
    }

    /// Side by side they are as wide as each other. Where half the phone is too narrow for the first,
    /// it is as wide as its words.
    @ViewBuilder
    private func sends(wide: Bool, alike: Bool = false) -> some View {
        Button {
            model.interrupt(store.ref)
            send(.now)
        } label: {
            Text("Interrupt and send")
        }
        .buttonStyle(CapsuleStyle(kind: .quiet, height: 44, wide: wide))
        .layoutPriority(alike ? 0 : 1)
        .accessibilityIdentifier("send-now")
        Button { send(.queue) } label: {
            // The longer words, unseen, so that both fit only where half the width holds them.
            ZStack {
                if alike { Text("Interrupt and send").hidden() }
                Text("Add to queue")
            }
        }
        .buttonStyle(CapsuleStyle(kind: .primary, height: 44))
        .accessibilityIdentifier("send-queue")
    }

    private func send(_ when: When) {
        if let why = store.send(when: when, to: session) { model.problem = why }
    }

    private var addMenu: some View {
        Menu {
            Button("Photo Library", systemImage: "photo") { choosingPhotos = true }
            if UIImagePickerController.isSourceTypeAvailable(.camera) {
                Button("Take Photo", systemImage: "camera") { takingPhoto = true }
            }
            Button("Choose File", systemImage: "folder") { choosingFiles = true }
        } label: {
            Image(systemName: "plus")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(.inkSecond)
                .frame(width: 36, height: 36)
                .background(Color.fill, in: Circle())
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .accessibilityLabel("Attach a picture or file")
        .accessibilityIdentifier("attach")
    }

    /// Over the plus, where a field of two lines leaves room.
    private func stopButton(_ commands: Commands) -> some View {
        Button(action: commands.stop) {
            Image(systemName: "stop.fill")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(.ink)
                .frame(width: 36, height: 36)
                .background(Color.fillStrong, in: Circle())
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .disabled(commands.stopping)
        .opacity(commands.stopping ? 0.4 : 1)
        .accessibilityLabel("Stop")
        .accessibilityIdentifier("stop")
    }

    private var sendButton: some View {
        let on = store.canSend && open
        return Button {
            send(.queue)
        } label: {
            Image(systemName: agent ? "arrow.up" : "return")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(on ? Color.onSage : Color.inkThird)
                .frame(width: 34, height: 34)
                .background(on ? Color.sageFill : Color.fill, in: Circle())
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .disabled(!on)
        .animation(Motion.fade, value: on)
        .accessibilityLabel(agent ? "Send" : "Run")
        .accessibilityIdentifier("send")
    }

    private var chips: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 6) {
                ForEach(store.files) { file in
                    AttachmentChip(file: file, retry: { store.upload(file.id) }, remove: { store.remove(file.id) })
                }
                ForEach(store.coming, id: \.self) { id in
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.mini)
                        Text("Getting the file").font(Type.noteStrong)
                        Button { store.coming.removeAll { $0 == id } } label: {
                            Image(systemName: "xmark")
                                .font(.caption.weight(.bold))
                                .foregroundStyle(.inkThird)
                                .frame(width: 44, height: 44)
                                .contentShape(Rectangle())
                        }
                        .accessibilityLabel("Don't attach the file")
                    }
                    .padding(.leading, Space.s)
                    .background(Color.fill, in: Capsule())
                    .fixedSize()
                }
            }
        }
        .scrollIndicators(.hidden)
        .barSize()
        .padding(.leading, 52)
    }

    /// The text after an open "[" before the cursor, if it may name an attached file.
    private var fileOffer: (start: Int, names: [String])? {
        let ns = store.draft as NSString
        guard focused, cursor > 0, cursor <= ns.length, !store.files.isEmpty else { return nil }
        let before = ns.substring(to: cursor)
        guard let open = before.lastIndex(of: "[") else { return nil }
        let query = before[before.index(after: open)...]
        guard !query.contains("]"), !query.contains("\n"), query.count <= 40 else { return nil }
        let names = store.files.map(\.name).filter { query.isEmpty || $0.localizedCaseInsensitiveContains(query) }
        guard !names.isEmpty else { return nil }
        return (before[..<open].utf16.count, names)
    }

    private func offerRow(_ offer: (start: Int, names: [String])) -> some View {
        ScrollView(.horizontal) {
            HStack(spacing: 6) {
                ForEach(offer.names, id: \.self) { name in
                    Button {
                        let ns = store.draft as NSString
                        let token = "[\(name)] "
                        store.draft = ns.substring(to: offer.start) + token + ns.substring(from: cursor)
                        cursor = offer.start + (token as NSString).length
                    } label: {
                        Label(name, systemImage: "doc")
                            .font(Type.secondStrong)
                            .foregroundStyle(.sageText)
                            .padding(.horizontal, Space.s)
                            .frame(minHeight: 44)
                            .background(Color.sageTint, in: Capsule())
                    }
                    .buttonStyle(PressStyle())
                    .accessibilityIdentifier("offer-\(name)")
                }
            }
        }
        .scrollIndicators(.hidden)
        .barSize()
        .padding(.leading, 52)
    }
}

private struct AttachmentChip: View {
    let file: PendingFile
    let retry: () -> Void
    let remove: () -> Void

    var body: some View {
        HStack(spacing: 6) {
            switch file.state {
            case .uploading(let done):
                ProgressView(value: done).progressViewStyle(.circular).controlSize(.mini)
            case .ready:
                Image(systemName: "doc").font(.footnote)
            case .failed:
                Image(systemName: "exclamationmark.triangle").font(.footnote).foregroundStyle(.danger)
            }
            Text(file.name).font(Type.noteStrong).lineLimit(1).truncationMode(.middle).frame(maxWidth: 160)
            if case .failed = file.state {
                Button("Try again", action: retry)
                    .font(Type.noteStrong)
                    .foregroundStyle(.sageText)
                    .frame(minHeight: 44)
            }
            Button(action: remove) {
                Image(systemName: "xmark")
                    .font(.caption.weight(.bold))
                    .foregroundStyle(.inkThird)
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .accessibilityLabel("Remove \(file.name)")
        }
        .padding(.leading, Space.s)
        .background(Color.fill, in: Capsule())
        .fixedSize()
        .accessibilityElement(children: .contain)
    }
}
