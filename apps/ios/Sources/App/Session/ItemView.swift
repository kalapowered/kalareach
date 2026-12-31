// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// How each kind of item in a conversation is drawn.

import SwiftUI

/// What was asked about a run, told on the run's own row.
enum RunAsk: Equatable {
    case waiting, denied
}

struct ItemView: View {
    let item: Item
    let store: ConversationStore
    let session: Session?
    var asked: RunAsk?

    @Environment(AppModel.self) private var model

    var body: some View {
        switch item.what {
        case .said(let text, let files, let queued, let held):
            // A shell's line that waits is kept by the computer too, so it can be taken back.
            if held || queued && session?.kind == .shell {
                HeldView(
                    text: text, files: files.map(\.name), item: item.id, store: store, front: session?.front,
                    waits: !held)
            } else {
                SaidBubble(text: text, files: files.map(\.name), note: queued ? queuedNote : nil, outlined: queued)
            }
        case .wrote(let text, let writing):
            MarkdownView(text: text, writing: writing).linksStart(in: item.from)
        case .thought(let text):
            ThoughtLine(text: text)
        case .ran(
            let title, let detail, let state, let output, let more, let exit, let took, let folder, let icon, let words
        ):
            if item.isCommand(in: session) {
                CommandBlockItem(
                    title: title, state: state, output: output, more: more, exit: exit, took: took,
                    folder: folder.map { Words.folder($0, home: home) }, at: item.at, item: item.id, store: store)
            } else {
                ToolLine(
                    title: title, detail: detail, state: state, asked: asked, output: output, more: more,
                    took: took, folder: folder.map { Words.folder($0, home: home) }, icon: icon, reads: words,
                    item: item.id, rev: item.rev, store: store)
                    .linksStart(in: item.from)
            }
        case .edited(let file, let created, let added, let removed, let diff):
            EditedLine(
                machine: store.ref.machine, file: file, created: created, added: added, removed: removed, diff: diff)
        case .file(let file):
            FileCard(machine: store.ref.machine, file: file)
        case .link(let url, let port, let title, let up):
            WebCard(machine: store.ref.machine, url: url, port: port, title: title, up: up)
        case .plan(let text):
            PlanCard(text: text)
        case .todo(let entries):
            TodoCard(entries: entries)
        case .asked(let ask, let title, let detail, let reply):
            AskedItem(machine: store.ref.machine, ask: ask, title: title, detail: detail, reply: reply)
        case .note(let text, let bad):
            Text(text)
                .font(Type.note)
                .foregroundStyle(bad ? Color.danger : Color.inkThird)
                .multilineTextAlignment(.center)
                .frame(maxWidth: .infinity)
        case .unknown:
            EmptyView()
        }
    }

    private var home: String { model.card(store.ref.machine)?.machine.home ?? "" }

    /// Beside a card it is the person that it waits for.
    private var queuedNote: String {
        switch model.openAsks.first(where: { $0.ref == store.ref && !model.isAnswered($0) })?.ask.what {
        case .question: "Waits until you answer the question"
        case .permission: "Waits until you allow or deny"
        default: "Waits until \(session?.displayName ?? "it") is done"
        }
    }
}

extension Item {
    /// The run that an ask is about, whose row the two share.
    var askedRun: String? {
        guard case .asked = what, id.hasSuffix("/ask") else { return nil }
        return String(id.dropLast(4))
    }

    var isOpenRun: Bool {
        if case .ran(_, _, .open, _, _, _, _, _, _, _) = what { true } else { false }
    }

    /// A command of the shell's own. What an agent did here says more, a picture or what it was about,
    /// and keeps its look in the shell once the agent has ended.
    func isCommand(in session: Session?) -> Bool {
        guard case .ran(_, let detail, _, _, _, _, _, _, let icon, let words) = what else { return false }
        return session?.kind == .shell && detail.isEmpty && icon.isEmpty && !words
    }

    var isRun: Bool {
        switch what {
        case .ran, .edited: true
        default: false
        }
    }

    /// Tool lines sit close together, everything else has room around it.
    var isToolLine: Bool {
        switch what {
        case .ran, .edited, .thought: true
        default: false
        }
    }
}

/// What I said, on the right.
struct SaidBubble: View {
    let text: String
    let files: [String]
    var note: String? = nil
    var outlined = false
    var sending = false
    /// It didn't go, so it isn't read out as said.
    var unsent = false

    /// The room left of my own messages, where "Sending" stands, as large as the person's text.
    @ScaledMetric(relativeTo: .caption) private var gutter: CGFloat = 56
    @Environment(\.dynamicTypeSize) private var type

    var body: some View {
        VStack(alignment: .trailing, spacing: 3) {
            VStack(alignment: .leading, spacing: Space.xs) {
                if !files.isEmpty {
                    FlowLayout(spacing: 6) {
                        ForEach(files, id: \.self) { name in
                            Label(name, systemImage: "doc")
                                .font(Type.small.weight(.semibold))
                                .lineLimit(1)
                                .padding(.horizontal, Space.xs)
                                .padding(.vertical, Space.xxs)
                                .background(Color.ground, in: Capsule())
                        }
                    }
                }
                if !text.isEmpty {
                    Text(text).font(Type.body).textSelection(.enabled)
                }
            }
            .foregroundStyle(outlined ? Color.inkSecond : Color.ink)
            .padding(.horizontal, 15)
            .padding(.vertical, 9)
            .background(outlined ? Color.clear : Color.fill,
                        in: RoundedRectangle(cornerRadius: Radius.bubble, style: .continuous))
            .overlay {
                if outlined {
                    RoundedRectangle(cornerRadius: Radius.bubble, style: .continuous).strokeBorder(Color.line)
                }
            }
            // Beside the message, so that nothing moves when it arrives: a line under it would drop
            // the conversation just before the answer lifts it again.
            .overlay(alignment: .bottomLeading) {
                if sending {
                    Group {
                        // The word would take the room that the message needs.
                        if type.isAccessibilitySize { Image(systemName: "clock") } else { Text("Sending") }
                    }
                    .font(Type.small)
                    .foregroundStyle(.inkThird)
                    .fixedSize()
                    .barSize()
                    .padding(.bottom, Space.xxs)
                    // No width of its own, so that it ends where the message begins.
                    .frame(width: 0, alignment: .trailing)
                    .offset(x: -Space.xs)
                }
            }
            if let note {
                Text(note).font(Type.small).foregroundStyle(.inkThird)
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, type.isAccessibilitySize ? 36 : gutter)
        .accessibilityElement(children: .combine)
        .accessibilityLabel(
            "\(sending ? "Sending" : unsent ? "Not sent" : "You said"): \(([text] + files).filter { !$0.isEmpty }.joined(separator: ", "))")
    }
}

/// Something on its way to the machine.
struct SendingView: View {
    let sending: Sending
    let store: ConversationStore
    @State private var copied = false

    var body: some View {
        VStack(alignment: .trailing, spacing: Space.xxs) {
            SaidBubble(
                text: store.concealed.contains(sending.text) ? "••••••" : sending.text,
                files: sending.files.map(\.name), outlined: sending.failed != nil,
                sending: sending.failed == nil && !sending.waiting, unsent: sending.failed != nil)
            if let failed = sending.failed {
                Text(failed.text)
                    .font(Type.small)
                    .foregroundStyle(.danger)
                    .multilineTextAlignment(.trailing)
                UnderMessage {
                    // Another program in front would take the words for something else. What may be a
                    // password isn't put on the clipboard.
                    if sending.again {
                        Button { store.retry(sending.id) } label: { Text("Send again").frame(minHeight: 44) }
                    } else if !store.concealed.contains(sending.text) {
                        Button {
                            UIPasteboard.general.string = sending.text
                            copied = true
                        } label: {
                            Text(copied ? "Copied" : "Copy").frame(minHeight: 44)
                        }
                    }
                    Button { store.cancel(sending.id) } label: { Text("Delete").frame(minHeight: 44) }
                }
                .underMessage()
            } else if sending.waiting {
                UnderMessage {
                    Text("Waiting to send").font(Type.small).foregroundStyle(.inkThird)
                    Button { store.cancel(sending.id) } label: { Text("Delete").frame(minHeight: 44) }
                        .underMessage()
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
    }
}

/// A message that the computer keeps: one that was waiting when the agent was stopped, until the person says, or a
/// line that waits for the shell's command to end.
private struct HeldView: View {
    let text: String
    let files: [String]
    let item: String
    let store: ConversationStore
    let front: UInt64?
    let waits: Bool

    @Environment(AppModel.self) private var model
    @State private var deleting = false

    var body: some View {
        VStack(alignment: .trailing, spacing: Space.xxs) {
            SaidBubble(text: text, files: files, outlined: true, unsent: !waits)
            UnderMessage {
                Text(waits ? "Waits for the command that runs" : "Not sent").font(Type.small).foregroundStyle(.inkThird)
                Group {
                    if !waits {
                        Button { run("held/send") } label: { Text("Send").frame(minHeight: 44) }
                            .accessibilityIdentifier("held-send")
                    }
                    Button { deleting = true } label: { Text("Delete").frame(minHeight: 44) }
                        .accessibilityIdentifier("held-delete")
                }
                .underMessage()
                // A second tap must not send it twice.
                .disabled(front == nil || store.answeringHeld.contains(item))
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        // The words go with it, so it asks first.
        .confirmationDialog("Delete this message?", isPresented: $deleting, titleVisibility: .visible) {
            Button("Delete message", role: .destructive) { run("held/delete") }
        } message: {
            Text(waits ? "It won't run." : "It wasn't sent, and its words can't be brought back.")
        }
        .clears { deleting = false }
    }

    private func run(_ command: String) {
        guard let front else { return }
        store.answeringHeld.insert(item)
        Task {
            do {
                try await model.core.run(
                    machine: store.ref.machine, session: store.ref.session, front: front, command: command, value: item)
            } catch {
                model.problem = Trouble.words(error)
            }
            store.answeringHeld.remove(item)
        }
    }
}

/// The words and buttons under a message: side by side while each fits whole, else one per line.
private struct UnderMessage<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: Space.m) { content }
            VStack(alignment: .trailing, spacing: 0) { content }
        }
    }
}

private extension View {
    /// The look of the words under a message that are buttons.
    func underMessage() -> some View {
        font(Type.noteStrong).foregroundStyle(.sageText).buttonStyle(PressStyle())
    }
}

/// The agent's thinking, closed until asked for.
private struct ThoughtLine: View {
    let text: String
    @State private var open = false
    @Environment(\.scrollHand) private var hand
    @Environment(\.accessibilityReduceMotion) private var reduce

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xxs) {
            Button {
                if !open { hand?.opens() }
                withAnimation(Motion.either(Motion.quick, reduce: reduce)) { open.toggle() }
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: "sparkles").font(.footnote).foregroundStyle(.inkThird).iconColumn()
                    Text("Thinking").font(Type.second).foregroundStyle(.inkSecond)
                    Image(systemName: "chevron.right")
                        .font(.caption2.weight(.bold))
                        .foregroundStyle(.inkThird)
                        .rotationEffect(.degrees(open ? 90 : 0))
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(PressStyle(scale: 0.99))
            if open {
                Text(text)
                    .font(Type.second)
                    .foregroundStyle(.inkSecond)
                    .textSelection(.enabled)
                    .padding(.leading, 28)
                    .transition(.opacity)
            }
        }
        .modifier(OpensInPlace(open: open))
        .accessibilityElement(children: .contain)
    }
}

/// A line from KalaReach's list of things the agent did, with its output one tap away.
private struct ToolLine: View {
    let title: String
    let detail: String
    let state: RunState
    let asked: RunAsk?
    let output: String
    let more: Bool
    let took: UInt64?
    /// Only where it isn't the one that the agent works in.
    let folder: String?
    let icon: String
    /// The output is words, such as an agent's report, and no program printed it.
    let reads: Bool
    let item: String
    let rev: UInt64
    let store: ConversationStore

    @State private var open = false
    @Environment(\.scrollHand) private var hand
    @State private var full = false
    /// Tapped in the sheet, to open after it.
    @State private var link: URL?
    @Environment(\.openURL) private var openLink
    @Environment(\.accessibilityReduceMotion) private var reduce
    @Environment(\.dynamicTypeSize) private var type

    private var hasMore: Bool { !output.isEmpty || !detail.isEmpty || more || folder != nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                guard hasMore else { return }
                if !open { hand?.opens() }
                withAnimation(Motion.either(Motion.quick, reduce: reduce)) { open.toggle() }
            } label: {
                HStack(spacing: 10) {
                    mark.iconColumn()
                    Beside {
                        VStack(alignment: .leading, spacing: 1) {
                            // Cut only where a tap shows the rest.
                            words.lineLimit(open ? nil : !hasMore ? 6 : type.isAccessibilitySize ? 3 : 2).asWritten()
                            if let command, !open {
                                Text(command).font(Type.monoSmall).codeSize().foregroundStyle(.inkThird).lineLimit(1)
                                    .frame(idealWidth: 0, maxWidth: .infinity, alignment: .leading)
                            }
                        }
                    } second: {
                        if let meta {
                            Text(meta)
                                .font(asked == nil ? Type.note : Type.noteStrong)
                                .foregroundStyle(metaColor)
                                .monospacedDigit()
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    if hasMore {
                        Image(systemName: "chevron.right")
                            .font(.caption2.weight(.bold))
                            .foregroundStyle(.inkThird.opacity(0.7))
                            .rotationEffect(.degrees(open ? 90 : 0))
                    }
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(PressStyle(scale: 0.99))
            .accessibilityHint(!hasMore ? "" : (open ? "Hides " : "Shows ") + (reads ? "the text" : "the output"))

            if open {
                VStack(alignment: .leading, spacing: Space.xs) {
                    if let folder {
                        Text("In \(folder)").font(Type.small).asWritten().foregroundStyle(.inkThird)
                    }
                    if !detail.isEmpty {
                        Text(detail).font(Type.monoSmall).codeSize().foregroundStyle(.inkSecond).textSelection(.enabled)
                    }
                    if reads {
                        SaidByAgent(start: output, more: more, item: item, rev: rev, store: store) { full = true }.id(rev)
                    } else if !output.isEmpty {
                        OutputText(output: output)
                    }
                    if more, !reads {
                        Button("Show all output") { full = true }
                            .font(Type.noteStrong)
                            .foregroundStyle(.sageText)
                            .buttonStyle(PressStyle())
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, Space.s)
                .padding(.vertical, Space.xs)
                .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
                .padding(.leading, 28)
                .padding(.bottom, 6)
                .transition(.opacity)
            }
        }
        .modifier(OpensInPlace(open: open))
        .sheet(isPresented: $full) {
            if let link { openLink(link) }
            link = nil
        } content: {
            if reads {
                WordsSheet(title: title, words: store.said[item]?.all ?? output, link: $link)
            } else {
                OutputSheet(title: title, item: item, store: store)
            }
        }
        // A link that was tapped in it just before doesn't open any more.
        .holdsBackSheet(full) { (full, link) = (false, nil) }
    }

    /// The command of a step whose title says what it is for, as its first line.
    private var command: String? {
        guard !detail.isEmpty, !namesAThing, !detail.hasPrefix("{") else { return nil }
        return detail.split(separator: "\n").first.map(String.init)
    }

    /// "Read Checkout.tsx": what it did in bold, the thing it did it to in monospace. Any other line,
    /// as a sentence about a command, reads as one piece.
    private var words: Text {
        let parts = title.split(separator: " ", maxSplits: 1).map(String.init)
        guard namesAThing else { return Text(title).font(Type.secondStrong).foregroundStyle(.ink) }
        let verb = Text(parts[0]).font(Type.secondStrong).foregroundStyle(.ink)
        return Text("\(verb) \(Text(parts[1]).font(Type.monoNote).foregroundStyle(.inkSecond))")
    }

    /// A word and a file or a folder, which the detail then has in full. A command's row has the
    /// command as its detail, or what was said about the command.
    private var namesAThing: Bool {
        let parts = title.split(separator: " ", maxSplits: 1)
        guard parts.count == 2, !detail.isEmpty else { return false }
        let name = String(parts[1])
        return detail == name || detail.hasSuffix("/" + name) || detail.hasSuffix("\\" + name)
    }

    private var metaColor: Color {
        switch asked {
        case .waiting: .amberText
        case .denied: .danger
        case nil: state == .failed ? .danger : .inkThird
        }
    }

    private var meta: String? {
        if let asked { return asked == .waiting ? "Waiting" : "Denied" }
        return switch state {
        case .running: nil
        case .open: "Open"
        case .failed: "Failed"
        case .stopped: "Stopped"
        case .good, .unknown: took.flatMap { $0 >= 1000 ? Words.took($0) : nil }
        }
    }

    @ViewBuilder
    private var mark: some View {
        if let asked {
            Image(systemName: asked == .waiting ? "questionmark.circle" : "xmark.circle")
                .font(.footnote.weight(.semibold))
                .foregroundStyle(metaColor)
        } else {
            running
        }
    }

    @ViewBuilder
    private var running: some View {
        switch state {
        case .running: Ring().frame(width: 12, height: 12)
        case .open: OpenMark(size: 12)
        case .failed: Image(systemName: "xmark").font(.footnote.weight(.bold)).foregroundStyle(.danger)
        case .stopped: Image(systemName: "stop.circle").font(.footnote).foregroundStyle(.inkThird)
        // A tick only where it is known to have gone well.
        case .good, .unknown:
            Image(systemName: Picture.symbol(icon) ?? (state == .good ? "checkmark.circle" : "circle"))
                .font(.footnote).foregroundStyle(.inkThird)
        }
    }
}

/// A program that is open and waits for the person: nothing turns, as nothing is being done.
private struct OpenMark: View {
    let size: CGFloat

    var body: some View {
        Circle().strokeBorder(Color.inkThird, lineWidth: 1.5)
            .frame(width: size - 3, height: size - 3)
            .frame(width: size, height: size)
    }
}

/// A command of a shell with what it printed.
private struct CommandBlockItem: View {
    let title: String
    let state: RunState
    let output: String
    let more: Bool
    let exit: Int32?
    let took: UInt64?
    let folder: String?
    let at: UInt64
    let item: String
    let store: ConversationStore

    @State private var full = false
    @Environment(\.dynamicTypeSize) private var type

    private static let shown = 14

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            let place = type.isAccessibilitySize
                ? AnyLayout(VStackLayout(alignment: .leading, spacing: 0)) : AnyLayout(HStackLayout())
            place {
                if let folder {
                    Text(folder).font(Type.monoSmall).codeSize().lineLimit(1).truncationMode(.head)
                        .accessibilityLabel("Folder \(folder)")
                }
                Spacer(minLength: Space.xs)
                Text(Words.clock(at))
            }
            .font(Type.small)
            .foregroundStyle(.inkThird)

            Beside(spacing: 10) {
                Text(title)
                    .font(Type.mono.weight(.bold))
                    .codeSize()
                    .textSelection(.enabled)
            } second: {
                status
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            if !output.isEmpty {
                OutputText(output: tail.text)
                    .padding(.top, 3)
            }
            if more || tail.cut {
                Button(more ? "Show all" : "\(tail.lines) lines, show all") { full = true }
                    .font(Type.noteStrong)
                    .foregroundStyle(.sageText)
                    .buttonStyle(PressStyle())
                    .frame(minHeight: 44)
                    .accessibilityIdentifier("show-all")
            }
        }
        .padding(.vertical, Space.xs)
        .padding(.leading, state == .failed ? Space.s : 0)
        .overlay(alignment: .leading) {
            if state == .failed { Rectangle().fill(Color.danger).frame(width: 3).padding(.vertical, 2) }
        }
        .hairline(.bottom, color: .line)
        .sheet(isPresented: $full) { OutputSheet(title: title, item: item, store: store) }
        .holdsBackSheet(full) { full = false }
        .accessibilityElement(children: .contain)
    }

    private var tail: (text: String, cut: Bool, lines: Int) {
        var lines = output.split(separator: "\n", omittingEmptySubsequences: false)
        if lines.last?.isEmpty == true { lines.removeLast() }
        guard lines.count > Self.shown else { return (output, false, lines.count) }
        return (lines.suffix(Self.shown).joined(separator: "\n"), true, lines.count)
    }

    @ViewBuilder
    private var status: some View {
        switch state {
        case .running:
            HStack(spacing: 5) {
                Ring().frame(width: 11, height: 11)
                Text("Running").font(Type.note).foregroundStyle(.inkSecond)
            }
        case .open:
            HStack(spacing: 5) {
                OpenMark(size: 11)
                Text("Open").font(Type.note).foregroundStyle(.inkSecond)
            }
        case .good:
            // Under a second the time says nothing.
            Label(took.flatMap { $0 >= 1000 ? Words.took($0) : nil } ?? "Done", systemImage: "checkmark")
                .font(Type.noteStrong)
                .foregroundStyle(.ok)
                .monospacedDigit()
        case .failed:
            Label(failure, systemImage: "xmark")
                .font(Type.noteStrong)
                .foregroundStyle(.danger)
                .monospacedDigit()
        case .stopped:
            Text("Stopped").font(Type.noteStrong).foregroundStyle(.inkThird)
        case .unknown:
            EmptyView()
        }
    }

    private var failure: String {
        if let took, took >= 1000 { return "Failed after \(Words.took(took))" }
        if let exit { return "Failed (\(exit))" }
        return "Failed"
    }
}

/// What one agent said to another: as an answer, a shade back. A long one goes on where its start ends, and one that
/// would hold up the app has a page of its own for the rest.
private struct SaidByAgent: View {
    /// More than reports usually have, and drawn in one go.
    private static let most = 16_000

    let start: String
    let more: Bool
    let item: String
    let rev: UInt64
    let store: ConversationStore
    let openAll: () -> Void

    @State private var asks = false
    @State private var failure: String?
    @Environment(\.scrollHand) private var hand

    /// The same row can say something else later: first what an agent was told, then its report.
    private var all: String? {
        guard more, let said = store.said[item], said.rev == rev else { return nil }
        return said.all
    }

    /// Up to the end of a line, unless all of it stands here.
    private func first(of all: String) -> String? {
        guard all.utf8.count > Self.most else { return nil }
        let first = all.prefix(Self.most)
        guard first.endIndex < all.endIndex else { return nil }
        return String(first[..<(first.lastIndex(of: "\n") ?? first.endIndex)])
    }

    var body: some View {
        let first = all.flatMap(first(of:))
        VStack(alignment: .leading, spacing: Space.xs) {
            MarkdownView(text: first ?? all ?? start, quiet: true)
            if first != nil { showAll(openAll) }
            if more, all == nil {
                if let failure { Text(failure).font(Type.note).foregroundStyle(.danger) }
                if asks {
                    QuietLine(text: "Getting the rest", busy: true)
                } else {
                    showAll { asks = true }
                }
            }
        }
        .task(id: asks) {
            guard asks else { return }
            failure = nil
            do {
                let words = try await store.output(of: item)
                guard !Task.isCancelled else { return }
                hand?.opens()
                if !words.isEmpty { store.said[item] = (rev, words) }
            } catch {
                failure = Trouble.words(error)
            }
            asks = false
        }
    }

    private func showAll(_ action: @escaping () -> Void) -> some View {
        Button("Show all", action: action)
            .font(Type.noteStrong)
            .foregroundStyle(.sageText)
            .buttonStyle(PressStyle())
    }
}

/// Output as it was printed: monospace, colours kept, scrolling sideways instead of wrapping.
struct OutputText: View {
    let output: String

    var body: some View {
        ScrollView(.horizontal) {
            Text(Ansi.attributed(output.hasSuffix("\n") ? String(output.dropLast()) : output))
                .font(Type.monoSmall)
                .foregroundStyle(.inkSecond)
                .textSelection(.enabled)
                .fixedSize(horizontal: true, vertical: true)
                .codeSize()
        }
        .scrollIndicators(.hidden)
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
        .fadingEdges()
    }
}

/// The whole output, fetched when asked for.
private struct OutputSheet: View {
    let title: String
    let item: String
    let store: ConversationStore

    @State private var lines: [String]?
    @State private var failure: String?

    var body: some View {
        TextSheet(title: title, copied: lines.map { lines in { lines.map(Ansi.plain).joined(separator: "\n") } }) {
            if let lines {
                ScrollView([.vertical]) {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                            Text(Ansi.attributed(line.isEmpty ? " " : line))
                                .font(Type.monoSmall)
                                .textSelection(.enabled)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(Space.m)
                    .codeSize()
                }
                .defaultScrollAnchor(.bottom)
            } else if let failure {
                Text(failure).font(Type.second).foregroundStyle(.inkSecond).padding(Space.xl)
            } else {
                QuietLine(text: "Getting the output", busy: true)
            }
        }
        .task {
            do {
                lines = try await store.output(of: item).components(separatedBy: "\n")
            } catch {
                failure = Trouble.words(error)
            }
        }
    }
}

private struct EditedLine: View {
    let machine: String
    let file: FileRef
    let created: Bool
    let added: UInt32
    let removed: UInt32
    let diff: String

    @State private var open = false
    @Environment(\.scrollHand) private var hand
    @Environment(\.accessibilityReduceMotion) private var reduce
    @Environment(\.dynamicTypeSize) private var type

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                if !open { hand?.opens() }
                withAnimation(Motion.either(Motion.quick, reduce: reduce)) { open.toggle() }
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: "pencil").font(.footnote).foregroundStyle(.inkThird).iconColumn()
                    Beside {
                        Text("\(Text(created ? "Created" : "Edited").font(Type.secondStrong).foregroundStyle(.ink)) \(Text(file.name).font(Type.monoNote).foregroundStyle(.inkSecond))")
                            .asWritten()
                            .lineLimit(type.isAccessibilitySize ? nil : 2)
                            .truncationMode(.middle)
                    } second: {
                        HStack(spacing: 6) {
                            if added > 0 { Text("+\(added)").foregroundStyle(.ok) }
                            if removed > 0 { Text("−\(removed)").foregroundStyle(.danger) }
                        }
                        .font(Type.note)
                        .monospacedDigit()
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    Image(systemName: "chevron.right")
                        .font(.caption2.weight(.bold))
                        .foregroundStyle(.inkThird.opacity(0.7))
                        .rotationEffect(.degrees(open ? 90 : 0))
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(PressStyle(scale: 0.99))
            .accessibilityHint(open ? "Hides the changes" : "Shows the file and the changes")

            if open {
                VStack(alignment: .leading, spacing: Space.xs) {
                    // Above the lines, which are many in a new file: most people want to see the file itself.
                    FileCard(machine: machine, file: file, label: "Open the file")
                    if !diff.isEmpty { DiffView(diff: diff, under: file.path) }
                }
                .padding(.top, 2)
                .padding(.bottom, 6)
                .transition(.opacity)
            }
        }
        .modifier(OpensInPlace(open: open))
    }
}

private struct PlanCard: View {
    let text: String

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            Label("Plan", systemImage: "list.bullet.rectangle")
                .font(Type.noteStrong)
                .foregroundStyle(.sageText)
            MarkdownView(text: text)
        }
        .padding(Space.m)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
    }
}

private struct TodoCard: View {
    let entries: [TodoEntry]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(Array(entries.enumerated()), id: \.offset) { _, entry in
                HStack(alignment: .firstTextBaseline, spacing: 10) {
                    Image(systemName: symbol(entry.state))
                        .font(.footnote)
                        .foregroundStyle(entry.state == .done ? Color.sage : Color.inkThird)
                        .iconColumn()
                    Text(entry.text)
                        .font(entry.state == .doing ? Type.secondStrong : Type.second)
                        .foregroundStyle(entry.state == .done ? Color.inkThird : Color.ink)
                        .strikethrough(entry.state == .done)
                }
                .accessibilityElement(children: .combine)
                .accessibilityValue(spoken(entry.state))
            }
        }
    }

    private func symbol(_ state: TodoState) -> String {
        switch state {
        case .done: "checkmark.circle.fill"
        case .doing: "circle.lefthalf.filled"
        default: "circle"
        }
    }

    private func spoken(_ state: TodoState) -> String {
        switch state {
        case .done: "done"
        case .doing: "in progress"
        default: "to do"
        }
    }
}
