// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

/// One session: what and where on one strong line, what it is doing on the quiet line.
struct SessionRow: View {
    let card: MachineCard
    let session: Session
    /// Off inside a card, where the list draws the dividers.
    var divided = true
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type
    /// How high a line of the name is.
    @ScaledMetric(relativeTo: .body) private var line: CGFloat = 22

    /// Where the light starts: just inside the leaf's lower end.
    private var leafEnd: CGFloat { line / 2 + 9.5 * min(line / 22, 1.6) - 1.5 }

    private var ask: Ask? { card.waits.first { $0.session == session.id } }
    private var needs: Bool { ask != nil || session.signal == .needsYou }

    var body: some View {
        TimelineView(.periodic(from: .now, by: 10)) { context in
            HStack(alignment: .top, spacing: 0) {
                SignalView(signal: needs ? .needsYou : session.signal)
                    // On the middle of the name's first line, whatever size the person reads.
                    .frame(height: line)
                    .padding(.leading, Space.xs)
                    .frame(width: Space.gutter)
                    .background(alignment: .top) {
                        if needs { Beam().padding(.top, leafEnd).padding(.leading, Space.xs).frame(height: leafEnd + 37) }
                    }
                VStack(alignment: .leading, spacing: 2) {
                    title(now: context.date)
                    detail(now: context.date)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.trailing, Space.m)
            }
            .padding(.top, 10)
            .padding(.bottom, 11)
        }
        .opacity(card.link.isConnected || model.isAway(card) ? 1 : 0.55)
        .background { if needs { NeedsWash() } }
        .hairline(.bottom, inset: Space.gutter, color: divided ? .lineSoft : .clear)
        .accessibilityElement(children: .combine)
    }

    private var folder: String { Words.folder(session.folder, home: card.machine.home) }

    @ViewBuilder
    private func title(now: Date) -> some View {
        // The name takes the lines it needs: a list row would else hold it to one with large text.
        let name = Text(session.displayName).font(Type.name).foregroundStyle(.ink)
            .lineLimit(type.isAccessibilitySize ? 3 : 2)
            .fixedSize(horizontal: false, vertical: true)
        let place = Text(folder).font(Type.monoSmall).foregroundStyle(.inkThird)
            .lineLimit(type.isAccessibilitySize ? 2 : 1).truncationMode(.head)
            .codeSize()
        let state = Text(needs ? "Needs you" : session.stateWords(now: now))
            .font(needs ? Type.secondStrong : Type.second)
            .foregroundStyle(needs ? Color.amberText : Color.inkSecond)
            .monospacedDigit()
        let chevron = Image(systemName: "chevron.right")
            .font(.caption.weight(.semibold))
            .foregroundStyle(.inkThird.opacity(0.7))
            .accessibilityHidden(true)

        // Name, folder and state on one line while all three fit whole. Else the folder goes below,
        // and with a long name or large text the state does too.
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline, spacing: Space.xs) {
                name
                place
                Spacer(minLength: 4)
                state.lineLimit(1)
                chevron
            }
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: Space.xs) {
                    name
                    Spacer(minLength: 4)
                    state.lineLimit(1)
                    chevron
                }
                // Cut to the width of the line above, never to make it wider.
                place.frame(idealWidth: 0, maxWidth: .infinity, alignment: .leading)
            }
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: Space.xs) {
                    name.frame(maxWidth: .infinity, alignment: .leading)
                    chevron
                }
                place
                state.fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    @ViewBuilder
    private func detail(now: Date) -> some View {
        if let ask {
            let waited = Words.span(now.timeIntervalSince(ask.since.date))
            switch ask.what {
            case .permission(let title, let detail, let detailIs, _, _, _):
                second("\(Words.wants(title, "Wants to")), waiting \(waited)")
                // One line stays as it came, as on the card.
                if detailIs == .text, detail.contains("\n") {
                    // The first line, without the signs of Markdown.
                    let first = String(detail.split(whereSeparator: \.isNewline).first?.drop { "# ".contains($0) } ?? "")
                    Text((try? AttributedString(markdown: first)) ?? AttributedString(first))
                        .font(Type.second).foregroundStyle(.ink).lineLimit(1)
                } else {
                    Text(detail).font(Type.monoNote).foregroundStyle(.ink)
                        .lineLimit(type.isAccessibilitySize ? 3 : 1)
                        .codeSize()
                }
            case .question(let questions):
                second(questions.first?.text ?? "Has a question")
            case .inTerminal(let text, _, _, _, _):
                // With no words of its own, the row says what Android's says.
                second(text.isEmpty ? "Asks in Terminal, waiting \(waited)" : text)
            case .unknown:
                second("Waiting for you")
            }
        } else if session.password != nil {
            second(lastWords)
        } else if case .working = session.state, !lastWords.isEmpty {
            // The last words of what works now.
            quiet(lastWords).foregroundStyle(.inkSecond)
        } else if !atRest.isEmpty {
            quiet(atRest).foregroundStyle(.inkThird)
        }
    }

    /// What tells two at rest in one folder apart. A shell's line says more than its command: how that went.
    private var atRest: String {
        let line = session.state == .idle ? lastWords : ""
        if session.isAgent { return session.quietLine.isEmpty ? line : session.quietLine }
        return line.isEmpty ? session.quietLine : line
    }

    private func quiet(_ words: String) -> some View {
        // The end of a command's line says how it went, so a long command loses its middle.
        Text(words).font(session.kind == .shell ? Type.monoNote : Type.second)
            .asWritten()
            .lineLimit(type.isAccessibilitySize ? 3 : 1)
            .truncationMode(session.kind == .shell ? .middle : .tail)
    }

    private func second(_ text: String) -> some View {
        // How long it has waited stands at the end of the line, so large text gives it a second one.
        Text(text).font(Type.second).foregroundStyle(.inkSecond)
            .lineLimit(type.isAccessibilitySize ? 3 : type > .large ? 2 : 1)
    }

    private var lastWords: String {
        session.line.split(separator: "\n").last.map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
    }
}
