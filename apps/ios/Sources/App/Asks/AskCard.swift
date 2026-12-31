// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What waits for an answer: who wants what, the command in full, Deny and Allow, and the rest behind
// "More". The same card sits above the bar in a session and in the sheet.

import SwiftUI

struct AskCard: View {
    let open: OpenAsk
    /// In the sheet the card has room, so the change is shown too.
    var roomy = false
    /// For what only the terminal can answer.
    var openTerminal: (() -> Void)? = nil
    /// Scrolls the page that the card is in back to its start.
    var toStart: () -> Void = {}

    @Environment(AppModel.self) private var model
    @Environment(\.verticalSizeClass) private var screenHeight
    @Environment(\.dynamicTypeSize) private var type
    @ScaledMetric(relativeTo: .subheadline) private var leaf: CGFloat = 1
    @State private var commandHeight: CGFloat = 52
    /// Not known before the change is laid out, and until then it counts as more than fits.
    @State private var changeHeight: CGFloat?
    @State private var whole = false

    private var answering: Answering? { model.answering[open.id] }
    /// With very large text the card is long and scrolls as one piece, past all that is asked and on to
    /// the answers. A part that scrolled inside it would catch the finger.
    private var inOnePiece: Bool { type.isAccessibilitySize }
    private var commandLimit: CGFloat { inOnePiece ? .infinity : roomy ? 240 : 112 }
    private var planLimit: CGFloat { inOnePiece ? .infinity : screenHeight == .compact ? 112 : roomy ? 340 : 200 }
    private var changeLimit: CGFloat { screenHeight == .compact ? 48 : roomy || inOnePiece ? 220 : 112 }
    /// More lines than any card shows: the rest is not worth laying out.
    private static let changeLines = 40

    var body: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            switch open.ask.what {
            case .permission(let title, let detail, let detailIs, let why, let diff, let always):
                headline(wants(title))
                // One line stays as it came: Markdown would take signs out of a path. So does a plan of which
                // Markdown would hide something.
                let plan = detailIs == .text && detail.contains("\n") && !Markdown.hides(detail)
                if plan {
                    prose(detail)
                } else {
                    command(detail, within: diff?.isEmpty == false ? fromFolder(detail) : nil)
                }
                if roomy || inOnePiece, let why, !why.isEmpty {
                    Text(why).font(Type.second).foregroundStyle(.inkSecond)
                }
                if !open.ask.changed.isEmpty {
                    Text(open.ask.changed)
                        .font(Type.noteStrong)
                        .foregroundStyle(.inkSecond)
                        .accessibilityIdentifier("ask-changed")
                }
                let longChange = diff.map { isLong($0, of: detail) } == true
                if let diff, !diff.isEmpty { change(diff, of: detail, long: longChange) }
                // The computer couldn't send all of it, it hides characters, or it is a change that has
                // to be seen and has nothing to show: no Allow from here.
                let hidden = open.ask.partlyShown || open.ask.seeFirst && (diff ?? "").isEmpty
                let longCommand = commandHeight > (plan ? planLimit : commandLimit)
                // A command is allowed only where all of it is. A long change keeps Allow only where the
                // computer says how much changes and not that it must be seen; an older one says neither.
                let unseen = longCommand || longChange && (open.ask.seeFirst || open.ask.changed.isEmpty)
                if longChange, !unseen, !hidden {
                    // Allow is right below, so the way to the rest has to be seen.
                    Button("Show all changes") { whole = true }
                        .buttonStyle(CapsuleStyle(kind: .plain, height: 44))
                        .accessibilityIdentifier("show-changes")
                } else if hidden || longCommand || longChange {
                    Text(
                        hidden ? "Not all of it can be shown here"
                            : longCommand ? "Too long to show here" : "Only the start is shown"
                    )
                    .font(Type.noteStrong)
                    .foregroundStyle(.amberText)
                    .accessibilityIdentifier("ask-cut")
                }
                PermissionAnswer(
                    open: open, always: always, answering: answering,
                    instead: hidden
                        ? openTerminal.map { PermissionAnswer.Instead(title: "Open Terminal", id: "ask-terminal", action: $0) }
                        : unseen ? PermissionAnswer.Instead(title: "Show all", id: "show-whole", action: { whole = true }) : nil,
                    allows: !hidden)
                    .sheet(isPresented: $whole) {
                        WholeAsk(
                            open: open, title: wants(title), detail: detail, plan: plan, why: why, diff: diff,
                            always: always, allows: !hidden)
                    }
                    // Not when it is this one's notification: it shows all of it already.
                    .clears { if model.openedAsk != open.id { whole = false } }
            case .question(let questions):
                // In the sheet, one question is the headline itself.
                let large = roomy && questions.count == 1
                headline("\(open.ask.appName) asks", font: large ? Type.noteStrong : nil)
                QuestionAnswer(
                    open: open, questions: questions, answering: answering,
                    limit: roomy || inOnePiece ? nil : screenHeight == .compact ? 100 : 280, large: large)
            case .inTerminal(let text, let rows, let keys, let seen, _):
                // A numbered menu is asked in its own words, with its choices on buttons.
                if !text.isEmpty, !menuChoices(rows: rows, keys: keys).isEmpty {
                    headline(text)
                } else {
                    headline("\(open.ask.appName) is waiting for you")
                    // The line that asks, whole, however long the path in it is: the keys under it answer it.
                    if !text.isEmpty {
                        Text(text).font(Type.name).asWritten().fixedSize(horizontal: false, vertical: true)
                    }
                }
                if keys.isEmpty {
                    Text("\(open.ask.appName) can only be answered in Terminal.")
                        .font(Type.second)
                        .foregroundStyle(.inkSecond)
                    if let openTerminal {
                        Button("Open Terminal", action: openTerminal).buttonStyle(.primary)
                    }
                } else {
                    // The card goes when the screen is back to normal, so a key doesn't put it away.
                    DialogAnswer(
                        machine: open.machine.id, title: text, rows: rows, keys: keys, seen: seen,
                        openTerminal: openTerminal, next: toStart
                    ) { [model] key in
                        try await model.deliver(open, .key(key: key, seen: seen))
                    }
                }
            case .unknown:
                headline("\(open.ask.appName) is waiting for you")
                if let openTerminal {
                    Button("Open Terminal", action: openTerminal).buttonStyle(.primary)
                }
            }
            AnswerFailed(answering: answering)
        }
        .sensoryFeedback(.success, trigger: answering?.state) { _, new in new == .done }
        .sensoryFeedback(.error, trigger: answering?.state) { _, new in
            if case .failed = new { true } else { false }
        }
        .settled()
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("ask-card")
    }

    /// A changed file inside the folder the agent works in, named as the notification names it: from
    /// that folder's name on, or from "~" where it is the home folder.
    private func fromFolder(_ path: String) -> String? {
        let folder = open.ask.folder
        // More than one line says more than a path, so it stays as it came.
        guard !folder.isEmpty, !path.contains("\n"),
              path.hasPrefix(folder + "/") || path.hasPrefix(folder + "\\") else { return nil }
        return Words.lastPart(folder, home: open.machine.home) + path.dropFirst(folder.count)
    }

    /// "Claude Code wants to run a command".
    private func wants(_ title: String) -> String {
        "\(open.ask.appName) wants to \(title.prefix(1).lowercased() + title.dropFirst())"
    }

    private func headline(_ text: String, font: Font? = nil) -> some View {
        // The mark's middle goes on the middle of the title's capitals.
        let capital = UIFont.preferredFont(forTextStyle: roomy ? .body : .subheadline).capHeight
        return HStack(alignment: .firstTextBaseline, spacing: 10) {
            Leaf().fill(Color.amberLeaf).frame(width: 6 * min(leaf, 1.6), height: 16 * min(leaf, 1.6))
                .accessibilityHidden(true)
                .alignmentGuide(.firstTextBaseline) { ($0.height + capital) / 2 }
            Text(text)
                .font(font ?? (roomy ? Type.name : Type.secondStrong))
                .foregroundStyle(.ink)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityAddTraits(.isHeader)
        }
    }

    private func isLong(_ diff: String, of detail: String) -> Bool {
        DiffView.isCut(diff, under: detail, most: Self.changeLines) || changeHeight.map { $0 > changeLimit } ?? true
    }

    /// As much of the change as fits. A tap shows all of it.
    private func change(_ diff: String, of detail: String, long: Bool) -> some View {
        Button {
            whole = true
        } label: {
            DiffView(diff: diff, under: detail, most: Self.changeLines, wraps: true)
                .fixedSize(horizontal: false, vertical: true)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { changeHeight = $0 }
                .frame(height: min(changeHeight ?? changeLimit, changeLimit), alignment: .top)
                .clipped()
                .mask {
                    VStack(spacing: 0) {
                        Color.black
                        LinearGradient(colors: [.black, long ? .clear : .black], startPoint: .top, endPoint: .bottom)
                            .frame(height: 24)
                    }
                }
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.99))
        .accessibilityHint("Shows the whole change")
        .accessibilityIdentifier("ask-change")
    }

    /// A plan is there to be read: set as written, with room for it. A long one scrolls like a command.
    private func prose(_ plan: String) -> some View {
        ScrollView {
            MarkdownView(text: plan, whole: true)
                .padding(Space.m)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { commandHeight = $0 }
        }
        .frame(height: min(commandHeight, planLimit))
        .scrollBounceBehavior(.basedOnSize)
        .background(Color.surface, in: RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
        .clipShape(RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
        .accessibilityIdentifier("ask-plan")
    }

    /// The command in full, or the name of the file to change. A long one scrolls inside the card, so
    /// the buttons stay where they are.
    private func command(_ detail: String, within file: String?) -> some View {
        ScrollView {
            Group {
                if let file {
                    Text(file)
                        .font(Type.mono)
                        .codeSize()
                        .foregroundStyle(.ink)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                } else {
                    CommandBlock(text: detail)
                }
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { commandHeight = $0 }
        }
        .frame(height: min(commandHeight, commandLimit))
        .scrollBounceBehavior(.basedOnSize)
        .clipShape(RoundedRectangle(cornerRadius: Radius.block, style: .continuous))
        .accessibilityIdentifier("ask-command")
    }
}

private struct AnswerFailed: View {
    let answering: Answering?

    var body: some View {
        if case .failed(let why) = answering?.state {
            Label(why, systemImage: "exclamationmark.triangle")
                .font(Type.noteStrong)
                .foregroundStyle(.danger)
                .accessibilityIdentifier("answer-failed")
        }
    }
}

/// The whole of what is asked, with the answer at its end: Allow is reached only past all of it.
private struct WholeAsk: View {
    let open: OpenAsk
    let title: String
    let detail: String
    /// The detail is a plan, to be read as written.
    let plan: Bool
    let why: String?
    let diff: String?
    let always: [Choice]
    /// Off where the card gives no Allow: seeing what there is of it doesn't make it whole.
    let allows: Bool

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: Space.m) {
                    Text(title).font(Type.name).fixedSize(horizontal: false, vertical: true)
                    if plan {
                        MarkdownView(text: detail, whole: true)
                    } else {
                        CommandBlock(text: detail)
                    }
                    if let why, !why.isEmpty { Text(why).font(Type.second).foregroundStyle(.inkSecond) }
                    if !open.ask.changed.isEmpty {
                        Text(open.ask.changed).font(Type.noteStrong).foregroundStyle(.inkSecond)
                    }
                    if let diff, !diff.isEmpty { DiffView(diff: diff, under: detail, most: .max, wraps: true) }
                    PermissionAnswer(open: open, always: always, answering: model.answering[open.id], allows: allows)
                        .settled()
                    AnswerFailed(answering: model.answering[open.id])
                }
                .padding(Space.page)
            }
            .navigationTitle(open.machine.name)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
        }
        .presentationBackground(Color.sheet)
    }
}

private struct PermissionAnswer: View {
    let open: OpenAsk
    let always: [Choice]
    let answering: Answering?
    /// Takes the place of Allow when the card can't show all of it.
    struct Instead {
        let title: String
        let id: String
        let action: () -> Void
    }

    var instead: Instead? = nil
    var allows = true

    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type
    @State private var telling = false
    @State private var say = ""
    @FocusState private var focused: Bool

    private var busy: Bool { answering?.state == .sending || answering?.state == .done }

    /// What is asked for, as the card's title has it.
    private var about: String? {
        if case .permission(let title, _, _, _, _, _) = open.ask.what { title } else { nil }
    }

    var body: some View {
        content
            .preference(key: WritesInCard.self, value: focused)
            .onAppear { read() }
            // It was behind the Terminal, and more may have been written in the sheet over that.
            .onChange(of: model.inTerminal) { read() }
            .onChange(of: telling) { _, new in model.drafts[open.id, default: AnswerDraft()].telling = new }
            .onChange(of: say) { _, new in model.drafts[open.id, default: AnswerDraft()].say = new }
    }

    private func read() {
        guard let draft = model.drafts[open.id] else { return }
        telling = draft.telling
        say = draft.say
    }

    private var content: some View {
        VStack(spacing: Space.xs) {
            if telling {
                let asks = "What should \(open.ask.appName) do instead?"
                if type.isAccessibilitySize { FieldName(asks) }
                // A title that wraps counts in the height of what scrolls, also where it isn't drawn.
                TextField(type.isAccessibilitySize ? "" : asks, text: $say, axis: .vertical)
                    .lineLimit(1...4)
                    .accessibilityLabel(asks)
                    .focused($focused)
                    .background { InView(wanted: focused, place: .whole, text: say) }
                    .disabled(busy)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, 10)
                    .background(Color.fill, in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
                    .accessibilityIdentifier("deny-say")
            }
            if type.isAccessibilitySize {
                // Deny and Allow stay one beside the other, so that both are in view at once. Longer
                // words need the whole width.
                let layout = instead == nil
                    ? AnyLayout(HStackLayout(spacing: Space.xs)) : AnyLayout(VStackLayout(spacing: Space.xs))
                layout { answers }
                more
            } else {
                HStack(spacing: Space.xs) {
                    answers
                    more
                }
            }
        }
        .animation(Motion.quick, value: telling)
    }

    @ViewBuilder
    private var answers: some View {
        button("Deny", allows: false, kind: .strong) {
            model.answer(open, with: .deny(say: telling && !say.isEmpty ? say : nil))
        }
        if !telling, let instead {
            Button(instead.title, action: instead.action)
                .buttonStyle(CapsuleStyle(kind: .primary, height: 46))
                .disabled(busy)
                .accessibilityIdentifier(instead.id)
        } else if telling || allows {
            button(telling ? "Deny and send" : "Allow", allows: !telling, kind: telling ? .strong : .primary) {
                model.answer(open, with: telling
                    ? .deny(say: say.isEmpty ? nil : say) : .allow(always: nil))
            }
        }
    }

    /// The button that was pressed shows a tick and the word once the machine has it.
    @ViewBuilder
    private func button(_ title: String, allows: Bool, kind: CapsuleStyle.Kind, action: @escaping () -> Void) -> some View {
        if telling, title == "Deny" {
            EmptyView()
        } else {
            let mine = answering?.allows == allows
            Button(action: action) {
                if mine, answering?.state == .done {
                    Label(answering?.word ?? "", systemImage: "checkmark")
                        .lineLimit(1)
                        .minimumScaleFactor(0.6)
                } else if mine, answering?.state == .sending {
                    ProgressView().tint(kind == .primary ? Color.onSage : Color.ink)
                } else {
                    // Heard alone, as with VoiceOver on the buttons only, "Allow" doesn't say what.
                    Text(title).accessibilityLabel(about.map { "\(title): \($0)" } ?? title)
                }
            }
            .buttonStyle(CapsuleStyle(kind: kind, height: 46))
            .disabled(busy && !mine)
            .allowsHitTesting(!busy)
            .accessibilityIdentifier(allows ? "allow" : "deny")
        }
    }

    private var more: some View {
        Menu {
            ForEach(instead == nil && allows ? always : [], id: \.id) { choice in
                // The line under the name says how far it goes.
                Button {
                    model.answer(open, with: .allow(always: choice.id))
                } label: {
                    Text(choice.name)
                    if !choice.detail.isEmpty { Text(choice.detail) }
                    Image(systemName: "checkmark.circle")
                }
            }
            if telling {
                Button("Back", systemImage: "arrow.uturn.left") {
                    telling = false
                    focused = false
                }
            } else {
                Button("Tell it what to do instead", systemImage: "text.bubble") {
                    telling = true
                    focused = true
                }
            }
        } label: {
            Group {
                if type.isAccessibilitySize {
                    Text("More").font(Type.button).dynamicTypeSize(...DynamicTypeSize.accessibility3)
                        .frame(maxWidth: .infinity)
                } else {
                    Image(systemName: "ellipsis").font(.system(size: 17, weight: .semibold))
                }
            }
            .foregroundStyle(.inkSecond)
            .frame(minWidth: 46, minHeight: 46)
            .background(Color.fill, in: Capsule())
            .contentShape(Capsule())
        }
        .disabled(busy)
        .accessibilityLabel("More")
        .accessibilityIdentifier("more-answers")
    }
}

/// What a field is for, above it: with very large text its own line has no room for the words.
private struct FieldName: View {
    let words: String
    init(_ words: String) { self.words = words }

    var body: some View {
        Text(words)
            .font(Type.second)
            .foregroundStyle(.inkSecond)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            // The field says it.
            .accessibilityHidden(true)
    }
}

private struct QuestionAnswer: View {
    let open: OpenAsk
    let questions: [Question]
    let answering: Answering?
    /// A long set of questions scrolls inside this height, so that "Send answer" stays in reach. Where
    /// the whole card scrolls there is none.
    let limit: CGFloat?
    /// The one question in a sheet, set as its headline.
    let large: Bool

    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type
    /// The question whose own answer is written.
    @FocusState private var writing: String?
    @AccessibilityFocusState private var heard: String?
    @State private var height: CGFloat = 0
    @State private var picked: [String: Set<String>] = [:]
    /// The questions that are in view.
    @State private var seen: Set<String> = []
    /// The question that is to be seen now.
    @State private var wanted: String?
    @State private var typed: [String: String] = [:]

    private var busy: Bool { answering?.state == .sending || answering?.state == .done }

    var body: some View {
        content
            .preference(key: WritesInCard.self, value: writing != nil)
            // Asked for once: the next tap may be for the same one.
            .onChange(of: wanted) { _, now in if now != nil { Task { wanted = nil } } }
            .onAppear { read() }
            // It was behind the Terminal, and more may have been written in the sheet over that.
            .onChange(of: model.inTerminal) { read() }
            .onChange(of: picked) { _, new in model.drafts[open.id, default: AnswerDraft()].picked = unsecret(new) }
            .onChange(of: typed) { _, new in model.drafts[open.id, default: AnswerDraft()].typed = unsecret(new) }
    }

    /// The answers as they are kept: what was taken out in the sheet is gone here too. A secret is only here, and
    /// stays as it is.
    private func read() {
        guard let draft = model.drafts[open.id] else { return }
        let secret = Set(questions.filter(\.secret).map(\.id))
        picked = picked.filter { secret.contains($0.key) }.merging(draft.picked) { _, kept in kept }
        typed = typed.filter { secret.contains($0.key) }.merging(draft.typed) { _, kept in kept }
    }

    /// What of the answers may be kept, and so written down: nothing of a secret's.
    private func unsecret<Value>(_ answers: [String: Value]) -> [String: Value] {
        let secret = Set(questions.filter(\.secret).map(\.id))
        return answers.filter { !secret.contains($0.key) }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            if let limit {
                ScrollView { all }
                    .scrollBounceBehavior(.basedOnSize)
                    .fadingEdges()
                    .frame(height: height == 0 ? nil : min(height, limit))
            } else {
                all
            }
            button
        }
    }

    private var all: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            ForEach(questions) { question in
                VStack(alignment: .leading, spacing: Space.xs) {
                    Text(question.text)
                        .font(large ? Type.machineName : Type.name)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityAddTraits(.isHeader)
                        .accessibilityFocused($heard, equals: question.id)
                        // Its words alone, with no answer below them, are not in view yet. On a phone on its
                        // side there is never room for all of this.
                        .padding(.bottom, Self.below)
                        .onScrollVisibilityChange(threshold: 0.7) { now in
                            if now { seen.insert(question.id) } else { seen.remove(question.id) }
                        }
                        .padding(.bottom, -Self.below)
                    ForEach(question.choices) { choice in
                        choiceRow(question, choice)
                    }
                    if question.free || question.choices.isEmpty {
                        field(question)
                    }
                }
                // One that is only written shows with its words while they fit.
                .background {
                    InView(
                        wanted: writing == question.id && question.choices.isEmpty, place: .whole,
                        text: typed[question.id] ?? "")
                }
                // It comes to stand below the edge that fades.
                .padding(.top, Self.fade)
                .background { InView(wanted: wanted == question.id, place: .start) }
                .padding(.top, -Self.fade)
            }
        }
        // What is on its way, or was sent, stays as it stands here.
        .allowsHitTesting(!busy)
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
    }

    private static let fade: CGFloat = 24
    private static let below: CGFloat = 44

    /// While one is answered and another isn't, it leads to that one if it is out of sight.
    private var button: some View {
        let open = questions.first { !answered($0) }
        let next = open.flatMap { questions.contains(where: answered) && !seen.contains($0.id) ? $0 : nil }
        return Button {
            guard let next else {
                // What is typed from now on wouldn't be sent.
                writing = nil
                return send()
            }
            // Whoever writes goes on writing where there is nothing to choose.
            let writes = writing != nil && next.choices.isEmpty
            if writes, writing != next.id {
                writing = next.id
                return
            }
            wanted = next.id
            heard = next.id
            // What is typed from now on must not go into the answer that is left behind, out of sight.
            if !writes { writing = nil }
        } label: {
            if answering?.state == .done {
                Label("Sent", systemImage: "checkmark")
            } else if answering?.state == .sending {
                ProgressView().tint(Color.onSage)
            } else {
                Text(next == nil ? "Send answer" : "Next question")
            }
        }
        .buttonStyle(CapsuleStyle(kind: .primary, height: 46))
        .disabled(next == nil && open != nil)
        .allowsHitTesting(!busy)
        .accessibilityIdentifier("send-answer")
    }

    private func choiceRow(_ question: Question, _ choice: Choice) -> some View {
        let on = picked[question.id, default: []].contains(choice.id)
        return Button {
            var now = picked[question.id, default: []]
            if question.many {
                if on { now.remove(choice.id) } else { now.insert(choice.id) }
            } else {
                now = [choice.id]
                typed[question.id] = nil
            }
            picked[question.id] = now
        } label: {
            HStack(spacing: Space.s) {
                Image(systemName: question.many
                    ? (on ? "checkmark.square.fill" : "square")
                    : (on ? "checkmark.circle.fill" : "circle"))
                    .foregroundStyle(on ? Color.sage : Color.inkThird)
                VStack(alignment: .leading, spacing: 1) {
                    Text(choice.name).font(Type.second).foregroundStyle(.ink)
                    if !choice.detail.isEmpty {
                        Text(choice.detail).font(Type.note).foregroundStyle(.inkThird)
                    }
                }
                .multilineTextAlignment(.leading)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Space.s)
            .frame(minHeight: 44)
            .background(on ? Color.sageTint : Color.fill,
                        in: RoundedRectangle(cornerRadius: Radius.small, style: .continuous))
        }
        .buttonStyle(PressStyle(scale: 0.99))
        .accessibilityAddTraits(on ? [.isSelected] : [])
    }

    @ViewBuilder
    private func field(_ question: Question) -> some View {
        let text = Binding {
            typed[question.id] ?? ""
        } set: { new in
            typed[question.id] = new
            // Writing an answer of one's own takes the place of a picked one.
            if !new.isEmpty, !question.many { picked[question.id] = [] }
        }
        let placeholder = question.choices.isEmpty ? "Your answer" : "Or write your own"
        // Above the field where it is large. A title that wraps counts in the height of what scrolls, also
        // where it isn't drawn.
        let title = type.isAccessibilitySize ? "" : placeholder
        let prompt = Text(title).foregroundStyle(Color.inkThird)
        let shape = RoundedRectangle(cornerRadius: Radius.small, style: .continuous)
        if type.isAccessibilitySize { FieldName(placeholder) }
        Group {
            if question.secret {
                SecureField(title, text: text, prompt: prompt)
            } else {
                TextField(title, text: text, prompt: prompt, axis: .vertical).lineLimit(1...4)
            }
        }
        .focused($writing, equals: question.id)
        .background {
            InView(
                wanted: writing == question.id && !question.choices.isEmpty, place: .whole,
                text: typed[question.id] ?? "")
        }
        .accessibilityLabel(placeholder)
        // More than one field may have this name.
        .accessibilityHint(question.text)
        .padding(.horizontal, Space.s)
        .padding(.vertical, 10)
        .frame(minHeight: 44)
        // A field to write in, not one more choice.
        .background(Color.surface, in: shape)
        .overlay(shape.strokeBorder(Color.line, lineWidth: 1))
        .accessibilityIdentifier("own-answer")
    }

    private func answered(_ question: Question) -> Bool {
        !picked[question.id, default: []].isEmpty
            || !(typed[question.id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func send() {
        let replies = questions.map { question in
            let text = (typed[question.id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let choices = question.choices.map(\.id).filter { picked[question.id, default: []].contains($0) }
            return QuestionReply(question: question.id, choices: choices, text: text.isEmpty ? nil : text)
        }
        model.answer(open, with: .replies(replies: replies))
    }
}
