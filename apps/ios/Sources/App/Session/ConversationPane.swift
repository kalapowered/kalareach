// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The conversation: live, following the end until the person scrolls up. Under it, in one stack
// that nothing can push away: what waits for an answer, the commands, and the bar.

import SwiftUI

struct ConversationPane: View {
    let store: ConversationStore
    let session: Session?
    /// False while the terminal is in front of it.
    let visible: Bool
    let openTerminal: () -> Void

    @Environment(AppModel.self) private var model
    @Environment(\.accessibilityReduceMotion) private var reduce
    @State private var commands: Commands?
    @State private var atEnd = true
    @State private var typing = false
    /// A finger holds one of the arrows under a full-screen program.
    @State private var arrowHeld = false
    /// Counts what the person did that moves a full-screen program's cursor.
    @State private var acted = 0
    /// The ask whose card was last shown. A card that goes fades where it stands, and keeps its room until
    /// then: what comes in its place would else be drawn over it.
    @State private var last: OpenAsk?
    @State private var cardHeight: CGFloat = 0
    /// The commands were there before the card was answered.
    @State private var hadCommands = false
    /// A program's screen has stayed empty for so long that empty is what it shows.
    @State private var stayedEmpty = false
    @Environment(\.verticalSizeClass) private var tall
    /// Somebody writes in a card: the keyboard is up, and the card needs the room.
    @State private var writes = false
    @Environment(\.dynamicTypeSize) private var type
    /// How high the pane is, which is what limits the card above the bar.
    @State private var height: CGFloat = 0

    var body: some View {
        Group {
            if let commands {
                if let screen = store.screen {
                    ScreenPane(store: store, screen: screen, session: session, acted: acted)
                        .barSize()
                } else {
                    ItemList(
                        store: store, session: session, commands: commands, visible: visible, fading: fading,
                        openTerminal: openTerminal, atEnd: $atEnd)
                }
            } else {
                Color.clear
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) { bottom }
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
        // Here, where nothing folds away: the row of commands does, when the keyboard goes.
        .background {
            if let commands {
                Color.clear
                    .sheet(isPresented: Bindable(commands).listOpen) { PaletteSheet(commands: commands) }
                    // Nor over the box: an ask that tries then is brought up once both are gone.
                    .holdsBackSheet(commands.listOpen || commands.filling != nil) { commands.close() }
                    // While the whole list is open, it asks for the line itself.
                    .fillAlert(commands, when: !commands.listOpen)
            }
        }
        .onAppear {
            if commands == nil { commands = Commands(model: model, ref: store.ref) }
        }
        .onChange(of: session) { _, _ in commands?.reload() }
        .onChange(of: typing) { _, typing in
            model.typing = typing || writes
            acted += 1
        }
        .onChange(of: writes) { _, writes in model.typing = typing || writes }
        // Only what the person does: a reply that comes later must not move the view from under them.
        .onChange(of: store.sending.count) { old, new in if new > old { acted += 1 } }
        .onChange(of: commands?.pressed) { _, _ in acted += 1 }
        .onChange(of: visible) { _, visible in if !visible { typing = false } }
        .task(id: drawingNothing) {
            stayedEmpty = false
            guard drawingNothing != nil else { return }
            try? await Task.sleep(for: .seconds(10))
            stayedEmpty = !Task.isCancelled
        }
    }

    /// The ask whose card goes now.
    private var fading: OpenAsk? { last.flatMap { $0.id == model.cards(for: store.ref).first?.id ? nil : $0 } }

    /// The number of the program whose screen has nothing on it yet, on a computer that is reached.
    private var drawingNothing: UInt64? {
        guard let session, session.kind == .screen, store.link == .connected else { return nil }
        // A line of the program's own, such as "Write to File:", is a picture too.
        let drawn = store.screen.map { screen in
            screen.cursor != nil || (screen.rows + [screen.status]).contains { !$0.allSatisfy(\.isWhitespace) }
        }
        return drawn == true ? nil : session.front
    }

    /// A program has the screen and the phone has no picture of it, or an old one: what is typed or
    /// confirmed now would go to something that nobody can see.
    private var unseen: Bool {
        session?.kind == .screen && (store.link != .connected || drawingNothing != nil && !stayedEmpty)
    }

    private var working: Bool {
        if case .working = session?.state { true } else { false }
    }

    /// An empty shell shows its programs as big buttons.
    private var showsStarts: Bool {
        guard let commands, store.screen == nil, store.loaded, store.items.isEmpty, store.sending.isEmpty else {
            return false
        }
        return session?.isAgent != true && !commands.starts.isEmpty
    }

    /// Under a full-screen program the arrows are keys of their own, and while a file is being edited
    /// a pull turns the pages, so the row of commands leaves both out.
    private var leftOut: Set<String> {
        guard let commands, let screen = store.screen else { return [] }
        let has = { (command: PaletteCommand, keys: [String]) in keys.contains { command.id.hasSuffix("/\($0)") } }
        return Set(commands.shown.map(\.command).filter {
            $0.isKey && has($0, ["up", "down", "left", "right"]) || screen.edits && has($0, ["page-up", "page-down"])
        }.map(\.id))
    }

    /// Goes at once, without the pause that a command has.
    private func press(_ arrow: TerminalController.Arrow) {
        guard let session, store.link == .connected else { return }
        acted += 1
        model.core.press(
            machine: store.ref.machine, session: store.ref.session, front: session.front, keys: [arrow.key])
    }

    /// A program has the whole screen, or is about to draw it.
    private var full: Bool { store.screen != nil || session?.kind == .screen }

    /// What is above the commands needs the height of their second row: on its side, on a small phone
    /// with the keyboard up, with very large text, and for a full-screen program while something is typed.
    private var low: Bool {
        tall == .compact || full && typing
            || height > 0 && height < (type.isAccessibilitySize ? 520 : 350)
    }

    private var bottom: some View {
        let offered = showsStarts ? Set(commands?.starts.map(\.id) ?? []) : leftOut
        let cards = model.cards(for: store.ref)
        // While something is typed on a low screen, the program's text needs the room. With very large
        // text what is written needs it, and so does a card.
        let large = type.isAccessibilitySize
        let cramped = typing && (store.screen != nil && tall == .compact || large && height < 320 && !store.draft.isEmpty)
            || large && !typing && !cards.isEmpty
        let closing = fading != nil
        // Answered, or gone from the computer, and still seen. Commands that come back then would push it away.
        let leaving = closing || cards.first.map { first in !model.askCards.contains { $0.id == first.id } } == true
        let rises = reduce ? AnyTransition.opacity : .move(edge: .bottom).combined(with: .opacity)
        // A page to read doesn't hold up the program, which may go on working under it.
        let asked = cards.contains { $0.ask.page == nil }
        // The commands make room while the person reads back.
        // Under the big buttons of an empty shell they stay only for what those don't offer.
        let offers = model.startingName(store.ref) == nil && !cramped
            && commands?.shown.contains { !offered.contains($0.command.id) } == true
            && (typing || atEnd || store.screen != nil)
        let shown = offers && (!leaving || hadCommands)
        return VStack(spacing: Space.xxs) {
            ProblemLine()
            // With the keyboard up only the commands and the bar stay. A half-written message keeps the
            // keyboard, so what waits says so in one line.
            if let open = cards.first, typing {
                Button {
                    typing = false
                } label: {
                    HStack(spacing: Space.xs) {
                        if open.ask.page == nil {
                            Leaf().fill(Color.amberLeaf).frame(width: 6, height: 16).accessibilityHidden(true)
                        }
                        // The name stands above, and with large text there is no room for it twice.
                        Text(open.ask.page.map { "\($0.name) is open" }
                            ?? (large ? "Waits for your answer" : "\(session?.displayName ?? "It") waits for your answer"))
                            .font(Type.secondStrong)
                            .multilineTextAlignment(.leading)
                        Spacer(minLength: Space.xs)
                        Text("Show").font(Type.secondStrong).foregroundStyle(.sageText)
                    }
                    .padding(.horizontal, Space.page)
                    .frame(minHeight: 44)
                    .barSize()
                    .contentShape(Rectangle())
                }
                .buttonStyle(PressStyle(scale: 0.98))
                .accessibilityIdentifier("show-ask")
            }
            // Kept while something is typed, out of sight, so that what is written in it stays.
            if closing || !cards.isEmpty {
                ZStack(alignment: .top) {
                    Color.clear.frame(height: closing ? cardHeight : 0)
                    if !closing, let open = cards.first {
                        // A long card scrolls, and leaves room for the commands, where they show, the bar and a
                        // line above.
                        SessionCard(
                            open: open, others: cards.count { $0.ask.page == nil } - 1, openTerminal: openTerminal,
                            limit: height == 0 ? .infinity
                                : max(height - (writes ? 60 : large ? 150 : 200), height * 0.55))
                            .padding(.horizontal, Space.xs)
                            .padding(.bottom, Space.xxs)
                            .frame(height: typing ? 0 : nil)
                            .clipped()
                            .opacity(typing ? 0 : 1)
                            .allowsHitTesting(!typing)
                            .accessibilityHidden(typing)
                            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { cardHeight = $0 }
                            .id(open.id)
                            .transition(.asymmetric(insertion: rises, removal: .opacity.animation(Motion.fade)))
                    }
                }
                .transition(.asymmetric(insertion: rises, removal: .identity))
            }
            if store.screen != nil { Unsent(store: store).barSize() }
            if let commands, shown, !writes {
                CommandRow(
                    commands: commands, working: working && !asked && commands.toStop != nil, low: low,
                    steady: full, blind: unseen, offered: offered)
                    // Grey like the arrows while the computer can't be reached: nothing would arrive.
                    .disabled(store.link != .connected)
                    .opacity(store.link == .connected ? 1 : 0.4)
                    .transition(.opacity)
            }
            if store.screen != nil {
                Arrows(press: press, held: $arrowHeld, reachable: { store.link == .connected }, wide: true)
                    .disabled(store.link != .connected)
                    .opacity(store.link == .connected ? 1 : 0.4)
                    .barSize()
                    .padding(.horizontal, Space.s)
            }
            if let question = session?.password {
                PasswordBar(store: store, question: question, typing: $typing).id(question)
            } else {
                let ready = model.awaitedName(store.ref) == nil
                Composer(
                    store: store, session: session, ready: ready, waiting: unseen, focused: $typing,
                    stops: cramped && working && !asked ? commands : nil)
                    // Kept, with what is in it, while somebody writes in a card.
                    .frame(height: writes ? 0 : nil)
                    .clipped()
                    .opacity(writes ? 0 : 1)
                    .allowsHitTesting(!writes)
                    .accessibilityHidden(writes)
            }
        }
        .padding(.top, Space.xxs)
        .padding(.bottom, Space.xs)
        .frame(maxWidth: 760)
        .frame(maxWidth: .infinity)
        .background(Color.ground)
        .animation(Motion.either(Motion.sheetOpen, reduce: reduce), value: cards.map(\.id) + [last?.id])
        .animation(Motion.fade, value: atEnd)
        .animation(reduce ? nil : Motion.quick, value: writes)
        // Out here, where it is heard too that the card has gone, and the bar comes back.
        .onPreferenceChange(WritesInCard.self) { [$writes] in $writes.wrappedValue = $0 }
        // A question that arrives must be seen. With nothing written, the keyboard just goes.
        .onChange(of: cards.first?.id) { _, waits in
            if waits != nil, store.draft.isEmpty { typing = false }
        }
        .onChange(of: shown, initial: true) { _, shown in hadCommands = shown }
        .task(id: cards.first?.id) {
            if last != nil { try? await Task.sleep(for: .milliseconds(140)) }
            if !Task.isCancelled { last = cards.first }
        }
    }
}

/// Under a full-screen program, what was said to it and didn't get through: the computer said no, it
/// waits for the computer, or it takes long. The conversation has these rows, and it isn't shown.
private struct Unsent: View {
    let store: ConversationStore
    /// On its way for longer than a moment.
    @State private var late: Set<String> = []

    var body: some View {
        let rows = store.sending.filter { $0.failed != nil || $0.waiting || late.contains($0.id) }
        VStack(spacing: 0) {
            if !rows.isEmpty {
                // As high as its rows, and it scrolls above that.
                ScrollView {
                    VStack(spacing: Space.xs) {
                        ForEach(rows) { SendingView(sending: $0, store: store).lineLimit(3) }
                    }
                    .padding(.horizontal, Space.page)
                    .padding(.vertical, Space.xxs)
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(maxHeight: 180)
                .fixedSize(horizontal: false, vertical: true)
            }
        }
        .task(id: store.sending.map(\.id)) {
            guard (try? await Task.sleep(for: .seconds(1.5))) != nil else { return }
            late = Set(store.sending.map(\.id))
        }
    }
}

private struct SessionCard: View {
    let open: OpenAsk
    let others: Int
    let openTerminal: () -> Void
    let limit: CGFloat
    /// Not at an edge: it would be held there, away from the field that somebody writes in.
    @State private var position = ScrollPosition()

    var body: some View {
        let page = open.ask.page
        Capped(limit: limit) {
            if let page {
                PageCard(open: open, page: page, openTerminal: openTerminal).id(open.id)
            } else {
                question
            }
        }
        .background {
            ZStack {
                Color.surface
                if page == nil { NeedsWash() }
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
                .strokeBorder(Color.line, lineWidth: 0.66)
        }
    }

    private var question: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.xs) {
                // One card for each ask: what was chosen for one must not stand on the next.
                AskCard(open: open, openTerminal: openTerminal, toStart: { position.scrollTo(y: 0) })
                    .id(open.id)
                if others > 0 {
                    Text(others == 1 ? "1 more after this" : "\(others) more after this")
                        .font(Type.note)
                        .foregroundStyle(.inkThird)
                }
            }
            .padding(Space.s)
        }
        .scrollPosition($position)
        .scrollBounceBehavior(.basedOnSize)
        .fadingEdges()
        .scrollIndicatorsFlash(onAppear: true)
    }
}

/// As high as its content and no higher than the limit or the room; past that the content scrolls.
private struct Capped: Layout {
    let limit: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let ideal = subviews[0].sizeThatFits(ProposedViewSize(width: proposal.width, height: nil))
        return CGSize(width: proposal.width ?? ideal.width, height: min(ideal.height, limit, proposal.height ?? .infinity))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        subviews[0].place(at: bounds.origin, proposal: ProposedViewSize(bounds.size))
    }
}

private struct ItemList: View {
    let store: ConversationStore
    let session: Session?
    let commands: Commands
    let visible: Bool
    /// What was asked on it comes into the list once its card is gone: the page moves once.
    let fading: OpenAsk?
    let openTerminal: () -> Void
    @Binding var atEnd: Bool

    @Environment(AppModel.self) private var model
    @Environment(\.accessibilityReduceMotion) private var reduce
    @Environment(\.scenePhase) private var phase
    @State private var position = ScrollPosition(edge: .bottom)
    /// What arrives brings the view along. A scroll up ends that, however small, until the person is
    /// at the end again.
    @State private var following = true
    /// Something arrived while the person was reading further up.
    @State private var unread = false
    @State private var loadingOlder = false
    @State private var hand = ScrollHand()
    /// How many of the last items are drawn. They are all drawn at once: a lazy stack guesses at the
    /// heights of the rows it hasn't drawn, and with long answers its guesses moved the page to where
    /// nothing was drawn.
    @State private var drawn = 60
    /// The page went to where the person stopped, so there is a way to the end, however near that is.
    @State private var jumped = false
    /// Earlier rows came in a moment ago.
    @State private var revealing = false
    /// The row that was the first one when the person began to read back, or when earlier ones last came in above.
    @State private var first: String?
    /// The place of the line about what is new, while that is on the screen.
    @State private var lineInView: UInt64?
    /// The page goes to that line: once its rows are drawn, and until it is there.
    @State private var going = Going.no
    @AccessibilityFocusState private var readsLine: Bool
    @State private var today = Date.now

    private enum Going { case no, drawing, there }

    var body: some View {
        let tail = tail
        // What is new begins above the screen, and the person hasn't been there since they came back.
        let up = following && tail.new > 0 && store.newSince.map { !$0.found && $0.place != lineInView } == true
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                let rows = tail.rows
                let held = first ?? rows.first?.id
                if tail.more || store.older {
                    QuietLine(text: "Earlier messages", busy: loadingOlder)
                        .frame(maxWidth: .infinity)
                }
                ForEach(rows) { row in
                    switch row {
                    case .item(let item, let tight, let asked, let above):
                        if let above { line(above) }
                        ItemView(item: item, store: store, session: session, asked: asked)
                            .background { if item.id == held { top(rows.first?.id) } }
                            // Tool lines belong together.
                            .padding(.top, tight ? -10 : 0)
                    case .sending(let sending):
                        SendingView(sending: sending, store: store)
                    }
                }
                if let since = workingSince {
                    WorkingLine(name: session?.displayName ?? "", since: since)
                }
                if let name = model.startingName(store.ref) {
                    // Not beside a card: that already says what it waits for.
                    if cards.isEmpty { StartingLine(name: name, openTerminal: openTerminal) }
                } else if !store.loaded, store.items.isEmpty {
                    QuietLine(text: "Getting the conversation", busy: true)
                        .frame(maxWidth: .infinity)
                } else if rows.isEmpty {
                    EmptyConversation(session: session, commands: commands)
                }
            }
            .padding(.horizontal, Space.page)
            .padding(.vertical, Space.s)
            .frame(maxWidth: 760)
            .frame(maxWidth: .infinity)
            .background {
                ScrollHandProbe(hand: hand, up: pulled) { reached($0, lifted: true) }
                    .frame(width: 0, height: 0)
                    .accessibilityHidden(true)
            }
            .coordinateSpace(.conversation)
            .environment(\.scrollHand, hand)
        }
        .scrollPosition($position)
        .defaultScrollAnchor(.bottom, for: .initialOffset)
        // The end stays in view as things grow, but only for somebody who follows it.
        .defaultScrollAnchor(following ? .bottom : .top, for: .sizeChanges)
        .scrollDismissesKeyboard(.interactively)
        // The phase and the geometry arrive after the fact: they start the following again, at the end
        // with no finger on the conversation. A finger ends it at once, through its own gesture.
        .onScrollPhaseChange { _, new, context in
            if new == .interacting { going = .no }
            if new == .idle { reached(context.geometry.below) }
        }
        .onScrollGeometryChange(for: ScrollGeometry.self) { @Sendable scroll in scroll } action: { old, new in
            hand.length = new.contentSize.height
            let resized = new.contentInsets != old.contentInsets || new.containerSize != old.containerSize
            if resized { hand.resized = .now }
            // Where the person stopped is at the top. From here on it is a page like any other: SwiftUI would
            // hold it at that point while rows come in above it.
            let arrived = going == .there && abs(new.contentOffset.y - hand.line) < 2
            if arrived {
                going = .no
                jumped = true
                position.isPositionedByUser = true
            }
            // The page went up, no finger or glide moves it and nothing else changed: VoiceOver, the status
            // bar or a key did. A bounce at the end is a glide, so it never counts. Nor does what comes right
            // after the room changed: the commands that appear move the page to and fro in several steps.
            if !hand.scrolling, new.contentOffset.y < old.contentOffset.y, new.contentSize == old.contentSize,
               !resized, new.below >= 1, hand.resized.duration(to: .now) > .milliseconds(500) {
                stop()
            }
            // Past the end, where nothing is, or short of it for somebody who follows: as after the
            // keyboard or the lock screen changed the room while the page stood still.
            if !hand.scrolling, new.below < -1 && new.contentOffset.y > 1 || following && resized && new.below > 1 {
                if new.contentSize.height < old.contentSize.height { hand.toEnd() } else { toEnd(animated: false) }
            }
            // Within a screen of the first row that is drawn, what came before it comes in. This is
            // asked on every move: that the line about it came into view is only told once. Not while the page gets
            // longer under somebody who reads: it is about to move on.
            if new.visibleRect.minY < new.containerSize.height, !loadingOlder, !revealing,
               following || new.contentSize.height <= old.contentSize.height, store.older || self.tail.more {
                loadOlder()
            }
            reached(new.below)
            // The commands fold away only well above the end, because folding changes this distance,
            // and only under the hand or on the way to where the person stopped, so that they don't go by
            // themselves.
            if !following, hand.scrolling || arrived, new.below > 200 { atEnd = false }
        }
        // One handler for all three, so that no second scroll cuts a glide short.
        .onChange(of: [saying, store.items.count, store.changes]) { old, new in
            // Somebody who reads further up keeps what is above them. A page of older ones changes nothing at
            // the end.
            if !following, new[1] > old[1], new[2] != old[2] { drawn += new[1] - old[1] }
            if new[0] > old[0] {
                // What the person just sent is always brought into view.
                follow()
                toEnd(animated: true)
            } else if new[2] != old[2] {
                if !following {
                    unread = true
                } else if !hand.scrolling {
                    // A new line glides in. One that only grows is followed at once: with words ten
                    // times a second a glide would always be under way when a finger lands.
                    toEnd(animated: new[1] > old[1])
                }
            }
        }
        .onAppear {
            guard following else { return }
            follow()
            store.seen()
        }
        .onChange(of: phase) { _, phase in
            guard phase == .active else { return }
            today = .now
            if following { toEnd(animated: false) }
        }
        .onChange(of: following, initial: true) { _, following in store.standsAtEnd = following }
        // In Terminal nobody sees what comes here.
        .onChange(of: visible) { _, visible in if visible { withAnimation(nil) { store.comesBack() } } }
        // A page that is only swiped past is not read, nor is one that has nothing yet.
        .task(id: looked && following && !store.items.isEmpty) {
            let reads = looked && following && !store.items.isEmpty
            if reads, (try? await Task.sleep(for: .seconds(1))) == nil { return }
            store.reads(reads)
        }
        // A full-screen program takes its place.
        .onDisappear { store.reads(false) }
        // A line that only flew past has not been seen.
        .task(id: looked ? lineInView : nil) {
            guard looked, let lineInView, lineInView == store.newSince?.place,
                  (try? await Task.sleep(for: .milliseconds(500))) != nil else { return }
            store.foundNew()
        }
        .modifier(Settles(following: following) { if !hand.scrolling { toEnd(animated: true) } })
        .overlay(alignment: .bottomTrailing) {
            // Only the button fades: what arrives in the conversation must not move with it.
            // One that is made while Terminal is in front can stay deaf to every tap.
            let shows = visible && (up || !atEnd || unread || jumped)
            ZStack {
                if shows { arrow(up: up, new: tail.new, more: tail.more) }
            }
            .animation(Motion.fade, value: shows)
        }
        // A list that was made empty and filled a moment later now and then stayed on its first
        // message. Made anew with what has arrived, it opens at the end.
        .id(store.loaded)
    }

    /// The conversation is in front, with nothing over it.
    private var looked: Bool { visible && phase == .active && model.nothingOver }

    /// Says when the first row goes down: something came in above it, and what somebody reads stays where it is.
    /// SwiftUI only holds a page that is at its end. How long the page got says less: something may have come in at
    /// the end too.
    private func top(_ now: String?) -> some View {
        Color.clear.onGeometryChange(for: CGFloat.self) { $0.frame(in: .conversation).minY } action: { old, new in
            guard !following else { return }
            hand.goesOn(by: new - old)
            first = now
        }
    }

    @ViewBuilder private func line(_ says: TimeLine.Says) -> some View {
        if case .new = says, let place = store.newSince?.place {
            TimeLine(says: says, today: today)
                .accessibilityFocused($readsLine)
                .accessibilityIdentifier("new-since")
                .onGeometryChange(for: Bool.self) { here in
                    let frame = here.frame(in: .scrollView)
                    return frame.maxY > 0 && frame.minY < here.bounds(of: .scrollView)?.height ?? 0
                } action: { inView in
                    if inView { lineInView = place } else if lineInView == place { lineInView = nil }
                }
                .onGeometryChange(for: CGFloat.self) { $0.frame(in: .conversation).minY } action: { top in
                    hand.line = top
                    if going == .drawing { toLine() }
                }
        } else {
            TimeLine(says: says, today: today).accessibilityIdentifier("time")
        }
    }

    /// To where the person stopped, and from there on to the end.
    private func arrow(up: Bool, new: Int, more: Bool) -> some View {
        Button {
            if up { return showLine(new, more: more) }
            follow()
            store.seen()
            toEnd(animated: true)
        } label: {
            let filled = up || unread
            Image(systemName: up ? "arrow.up" : "arrow.down")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(filled ? Color.onSage : Color.inkSecond)
                .frame(width: 40, height: 40)
                .background(filled ? Color.sageFill : .clear, in: Circle())
                // Glass that answers the finger itself can take the tap away from the button on iOS 26.
                .glassEffect(.regular, in: Circle())
                .frame(width: 48, height: 48)
                .contentShape(Circle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .padding(Space.xs)
        .transition(.opacity)
        .accessibilityLabel(up ? "Go to where you stopped" : unread ? "Go to the new messages" : "Go to the end")
        .accessibilityIdentifier(up ? "to-line" : "to-end")
    }

    /// All that is new is drawn first, if it isn't yet, while the page still stands at the end. With some of what
    /// is above it: that needn't come in right after the jump.
    private func showLine(_ new: Int, more: Bool) {
        guard more, new + 60 > drawn else { return toLine() }
        going = .drawing
        drawn = new + 60
    }

    /// The line goes to the top of the page. It jumps there: the way can be hundreds of rows long.
    private func toLine() {
        store.goesBack()
        stop()
        going = .there
        position.scrollTo(y: hand.line)
        readsLine = true
    }

    /// A finger moved the page up.
    private func pulled() {
        going = .no
        stop()
    }

    /// From here nothing brings the page along.
    private func stop() {
        guard following else { return }
        following = false
        first = tail.rows.first?.id
        // The page is held at the end until SwiftUI counts the scroll as the person's. Say so now.
        position.isPositionedByUser = true
    }

    /// At the end again with no finger on it: what arrives brings the view along once more.
    private func reached(_ below: CGFloat, lifted: Bool = false) {
        guard below < 1, lifted || !hand.down, going != .there, !following || !atEnd else { return }
        follow()
        store.seen()
    }

    private func follow() {
        following = true
        first = nil
        going = .no
        jumped = false
        atEnd = true
        unread = false
    }

    private enum Row: Identifiable {
        case item(Item, tight: Bool, asked: RunAsk?, above: TimeLine.Says?)
        case sending(Sending)

        var isItem: Bool { if case .item = self { true } else { false } }
        var isFirstNew: Bool { if case .item(_, _, _, .new) = self { true } else { false } }

        var id: String {
            switch self {
            case .item(let item, _, _, _): item.id
            case .sending(let sending): "sending/\(sending.id)"
            }
        }
    }

    /// Goes up with everything the person says. What failed and is sent again goes to the end, and there are no
    /// more of them than before.
    private var saying: Int { store.sending.count + store.sending.count { $0.after == nil } }

    /// The rows that are drawn, whether there are more above them, and how many are new to the person. Only items
    /// count, so that a failed message that is deleted brings in nothing at the top.
    private var tail: (rows: ArraySlice<Row>, more: Bool, new: Int) {
        let all = rows
        var left = drawn
        let counted = all.lastIndex { row in
            if row.isItem { left -= 1 }
            return left == 0
        } ?? 0
        // Never below the row that holds the page: once a card has gone, the row that it stood for comes back.
        let start = min(counted, all.firstIndex { $0.id == first } ?? counted)
        let new = all.firstIndex(where: \.isFirstNew).map { all[$0...].count(where: \.isItem) } ?? 0
        return (all[start...], start > 0, new)
    }

    /// The conversation, with each message that failed where it did, and what is on its way at the end.
    private var rows: [Row] {
        // Allowing a run and the run itself are one action, so they are one row.
        let runs = Set(store.items.lazy.filter(\.isRun).map(\.id))
        var asks: [String: RunAsk] = [:]
        var merged: Set<String> = []
        for item in store.items {
            guard let run = item.askedRun, runs.contains(run), case .asked(_, _, _, let reply) = item.what else {
                continue
            }
            merged.insert(item.id)
            if let reply {
                if reply.hasPrefix("Denied") { asks[run] = .denied }
            } else {
                asks[run] = .waiting
            }
        }
        // What a card shows isn't said here as well: its lines come once it has gone.
        let carded = Set(cards.map(\.ask.id))
        for item in store.items {
            guard case .asked(let ask, _, _, _) = item.what, carded.contains(ask) else { continue }
            merged.insert(item.id)
            if let run = item.askedRun { merged.insert(run) }
        }
        // The command that started the agent in front says only that it is open.
        let agent = session?.isAgent == true
        var previous = false
        // When the row above began. Of the first one here nothing is known while there are older ones.
        var last: UInt64?
        let zone = TimeZone.current.secondsFromGMT()
        var new = store.newSince
        var rows: [Row] = []
        var sending = store.sending[...]
        for item in store.items where !merged.contains(item.id) && !(agent && item.isOpenRun) {
            while let after = sending.first?.after, after < item.place, let failed = sending.popFirst() {
                rows.append(.sending(failed))
                previous = false
            }
            let tool = item.isToolLine && !item.isCommand(in: session)
            var above: TimeLine.Says?
            if let began = store.began(item) {
                if last.map({ $0.tenMinutes(zone) != began.tenMinutes(zone) }) ?? !store.older { above = .time(began) }
                last = began
            }
            if let since = new, item.place >= since.place, !item.isSaid {
                above = .new(since: since.seen)
                new = nil
            }
            rows.append(.item(item, tight: tool && previous && above == nil, asked: asks[item.id], above: above))
            previous = tool
        }
        return rows + sending.map(Row.sending)
    }

    /// The cards that are seen, with one that goes.
    private var cards: [OpenAsk] { model.cards(for: store.ref) + (fading.map { [$0] } ?? []) }

    /// An agent says it works, unless something waits or a card still says "Allowed": never both.
    private var workingSince: UInt64? {
        guard let session, session.isAgent, case .working(let since) = session.state,
              !cards.contains(where: { $0.ask.page == nil })
        else { return nil }
        return since
    }

    /// Draws more of what is here, and asks the computer for more once all of it is drawn.
    private func loadOlder() {
        loadingOlder = true
        revealing = true
        let ask = !tail.more
        drawn += 60
        Task {
            if ask { await store.loadOlder() }
            loadingOlder = false
            try? await Task.sleep(for: .milliseconds(300))
            revealing = false
        }
    }

    private func toEnd(animated: Bool) {
        // With no screen to draw on, a glide ends somewhere on the way.
        withAnimation(animated && !reduce && phase == .active ? Motion.quick : nil) {
            position.scrollTo(edge: .bottom)
        }
    }
}

/// Brings a page that follows the end there once it stands still. A line that comes together with a card, or
/// while a glide is under way, otherwise stays under the card.
private struct Settles: ViewModifier {
    let following: Bool
    let toEnd: () -> Void
    @State private var short = false

    func body(content: Content) -> some View {
        content
            .onScrollGeometryChange(for: Bool.self) { @Sendable scroll in scroll.below > 1 } action: { _, now in short = now }
            .task(id: short && following) {
                guard short, following, (try? await Task.sleep(for: .milliseconds(600))) != nil else { return }
                toEnd()
            }
    }
}

private extension ScrollGeometry {
    /// How much is under the screen. The visible rectangle reaches under the bottom stack, whose
    /// height is the inset.
    var below: CGFloat { contentSize.height + contentInsets.bottom - visibleRect.maxY }
}

/// A program that was started and isn't ready. Some ask something first, and only the terminal
/// shows that.
private struct StartingLine: View {
    let name: String
    let openTerminal: () -> Void
    @State private var late = false

    var body: some View {
        VStack(spacing: Space.s) {
            QuietLine(text: "Starting \(name)", busy: true)
            if late {
                Text("If it asks something first, answer in Terminal.")
                    .font(Type.second)
                    .foregroundStyle(.inkThird)
                    .multilineTextAlignment(.center)
                Button("Open Terminal", action: openTerminal)
                    .buttonStyle(CapsuleStyle(kind: .quiet, height: 44, wide: false))
                    .accessibilityIdentifier("starting-terminal")
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.top, Space.xl)
        .task {
            try? await Task.sleep(for: .seconds(5))
            late = true
        }
    }
}

private struct EmptyConversation: View {
    let session: Session?
    let commands: Commands
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        VStack(spacing: Space.m) {
            // Where there are buttons to start with, the field below says enough.
            if session?.isAgent == true || commands.starts.isEmpty {
                Text(session?.isAgent == true ? "Tell \(session?.displayName ?? "it") what to do." : "Type a command below.")
                    .font(Type.second)
                    .foregroundStyle(.inkThird)
                    .multilineTextAlignment(.center)
            }
            if session?.isAgent != true, !commands.starts.isEmpty {
                // With the largest text a name needs the whole width.
                let columns = Array(
                    repeating: GridItem(.flexible(), spacing: Space.xs), count: typeSize.isAccessibilitySize ? 1 : 2)
                LazyVGrid(columns: columns, spacing: Space.xs) {
                    ForEach(commands.starts) { start($0) }
                }
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.top, Space.xl)
    }

    /// One with choices, as Docker's and Git's, shows them at a tap: by itself it would only print
    /// the program's help.
    private func start(_ command: PaletteCommand) -> some View {
        Group {
            if case .pick(let choices, let now) = command.does {
                Menu {
                    ChoiceRows(choices: choices, now: now) { commands.run(command, value: $0) }
                } label: {
                    words(command)
                }
                .menuStyle(.button)
            } else {
                Button { commands.run(command) } label: { words(command) }
            }
        }
        .buttonStyle(CapsuleStyle(kind: .quiet, height: 52))
        .disabled(commands.onItsWay != nil)
        .accessibilityIdentifier("start-\(command.id)")
    }

    /// An alias says "Start" only when it starts an agent: "Start gs" for `git status` would promise
    /// something else. Any other alias is its name, with what it runs below.
    private func words(_ command: PaletteCommand) -> some View {
        let apps = model.card(commands.ref.machine)?.apps ?? []
        let agent = command.isAlias && apps.contains { $0.id == command.id && $0.agent }
        return HStack(spacing: Space.xs) {
            if commands.onItsWay == command.id { ProgressView() }
            VStack(spacing: 0) {
                HStack(spacing: Space.xxs) {
                    Text(agent ? "Start \(command.name)" : command.name)
                        .lineLimit(typeSize.isAccessibilitySize ? nil : 1)
                        .minimumScaleFactor(0.8)
                    // A tap shows choices first, and doesn't start anything.
                    if case .pick = command.does {
                        Image(systemName: "chevron.down")
                            .font(.caption2.weight(.bold))
                            .foregroundStyle(.inkThird)
                            .accessibilityHidden(true)
                    }
                }
                if command.isAlias, !agent {
                    // Two aliases may differ at the end only.
                    Text(command.hint).font(Type.monoSmall).foregroundStyle(.inkThird)
                        .lineLimit(typeSize.isAccessibilitySize ? nil : 1)
                        .codeSize()
                }
            }
        }
    }
}

private struct WorkingLine: View {
    let name: String
    let since: UInt64

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            HStack(spacing: 10) {
                Ring().frame(width: 13, height: 13)
                Text("\(name) is working · \(Words.span(context.date.timeIntervalSince(since.date)))")
                    .font(Type.second)
                    .foregroundStyle(.inkSecond)
                    .monospacedDigit()
            }
        }
        .accessibilityElement(children: .combine)
    }
}
