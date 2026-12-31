// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Adding a computer of the account and letting a new phone into it: the other screen shows a number,
// the person taps the same one here. Also the other way round, when this is the new phone, which
// takes nothing before Done.

import SwiftUI

struct JoinSheet: View {
    let request: JoinRequest

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduce
    @Environment(\.dynamicTypeSize) private var type
    @State private var joining: Joining?
    @State private var step: JoinStep?
    /// Which try this is, so that a late word of an earlier one is not shown.
    @State private var attempt = 0
    @State private var tapped = false
    /// How the closing screen of a new phone was answered.
    @State private var answer: Answer?
    @State private var answering = false
    /// "Not me" was tapped about a new phone, which is still on the account.
    @State private var turnedAway = false
    @State private var problem: String?
    @State private var removing = false
    /// Why "That wasn't me" is not finished.
    @State private var unfinished = ""

    /// `signingOut`: "That wasn't me" was tapped and our server has yet to hear of it.
    private enum Answer { case done, notMe, signingOut }

    var body: some View {
        // Large text must not push a button out of reach.
        GeometryReader { space in
            ScrollView {
                VStack(spacing: Space.l) {
                    content
                }
                .multilineTextAlignment(.center)
                .frame(maxWidth: 520)
                .padding(.horizontal, Space.page)
                .padding(.vertical, Space.l)
                .frame(maxWidth: .infinity, minHeight: space.size.height)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .presentationDetents(detents)
        .presentationDragIndicator(.visible)
        .presentationCornerRadius(Radius.sheet)
        .background(Color.sheet.ignoresSafeArea())
        // It stays until it is answered, also the next time the app is opened.
        .interactiveDismissDisabled(letIn != nil)
        .animation(Motion.either(Motion.quick, reduce: reduce), value: step)
        .onAppear {
            if request.kind == .letIn, model.account.letIn == nil { return dismiss() }
            model.joinUp = true
            // A new phone is asked about with its numbers up: the card is the question.
            if request.asksFirst || request.kind == .letIn { return }
            start()
        }
        // A computer that rose by itself, before anybody said yes to it. It comes again the next time.
        .clears { if request.asksFirst, step == nil { dismiss() } }
        .onDisappear {
            joining?.stop()
            model.comparing = false
            model.joinUp = false
        }
        // While numbers show, nothing comes up over them: a name in it could have a number in it.
        .onChange(of: step) { _, now in
            switch now {
            case .pick, .show, .confirming, .digits: model.comparing = true
            default: model.comparing = false
            }
        }
        // Gone without an answer here: this phone was signed out meanwhile, or the other one removed.
        .onChange(of: letIn) { before, now in
            if before != nil, now == nil, answer == nil, !answering { dismiss() }
        }
        .sensoryFeedback(.success, trigger: step) { _, now in
            if case .done = now, !isNewPhone { true } else { false }
        }
        .task(id: step) {
            guard case .done = step else { return }
            // On a new phone the closing screen is coming. If the other phone has left meanwhile,
            // nothing is.
            guard (try? await Task.sleep(for: .seconds(isNewPhone ? 3 : 2.2))) != nil else { return }
            if !isNewPhone || (model.account.letIn == nil && answer == nil && !answering) { dismiss() }
        }
        .task(id: answer) {
            guard answer == .done else { return }
            try? await Task.sleep(for: .seconds(1.6))
            dismiss()
        }
    }

    /// This phone is the new one of the two.
    private var isNewPhone: Bool { request.kind == .waiting || request.kind == .letIn }

    /// The other phone's name, while the closing screen waits for its answer.
    private var letIn: String? { isNewPhone ? model.account.letIn : nil }

    /// Numbers take the whole screen, so that no name behind them can be read beside them: one
    /// could have a number written into it.
    private var detents: Set<PresentationDetent> {
        if case .phone = request.kind { return [.large] }
        // Half a screen holds hardly more than the title then.
        if type.isAccessibilitySize { return [.large] }
        switch step {
        case .pick, .show, .confirming, .digits: return [.large]
        default: return [.medium, .large]
        }
    }

    @ViewBuilder
    private var content: some View {
        if let answer {
            answered(answer)
        } else if answering {
            title("Signing everybody out")
            ProgressView().controlSize(.large)
        } else if let letIn {
            closing(letIn)
        } else if case .phone(let device) = request.kind {
            newPhone(device)
        } else {
            other
        }
    }

    /// A new phone wants in, seen from a phone that is in.
    @ViewBuilder
    private func newPhone(_ device: AccountDevice) -> some View {
        switch step {
        case nil, .connecting, .pick:
            // The name as it was when this came up, before anything was dialled.
            title("\(device.name) wants to join your account")
            note("It can then open terminals on your computers.")
            if case .pick(let numbers) = step {
                note("Tap the number it shows.")
                // Two side by side don't fit in large text: a number must be seen whole.
                choices(numbers, columns: type.isAccessibilitySize ? 1 : 2)
            } else {
                ProgressView().controlSize(.large)
            }
            Button("Not me") {
                tapped = true
                turnedAway = true
                model.decline(device.id)
                joining?.notMe()
            }
            // Never the filled button: alone under the spinner, it would be taken for "OK".
            .buttonStyle(.plainLink)
            .disabled(tapped)
            .settled()
            .accessibilityIdentifier("not-me")
        case .confirming:
            title("Letting \(device.name) in")
            ProgressView().controlSize(.large)
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .done:
            check
            title("\(device.name) is let in")
            note("Now tap Done on it.")
        case .failed(let text, let again):
            title("Not let in")
            note(text)
            if turnedAway {
                if let problem { Text(problem).font(Type.second).foregroundStyle(.danger) }
                Button("Remove it from your account") { remove(device) }.buttonStyle(.primary)
                    .disabled(removing)
                    .accessibilityIdentifier("remove-phone")
            } else if again {
                Button("Try again", action: start).buttonStyle(.primary)
                Button("Not me") {
                    turnedAway = true
                    model.decline(device.id)
                    step = .failed(text: Self.strange, again: false)
                }
                .buttonStyle(.plainLink)
            }
            Button("Close") { dismiss() }.buttonStyle(.plainLink)
        case .show, .digits:
            EmptyView()
        }
    }

    @ViewBuilder
    private var other: some View {
        switch step {
        case nil:
            offer
        case .connecting:
            if isNewPhone {
                title("Open KalaReach on your other phone")
                note(Self.gone)
            } else {
                title("Reaching \(name)")
            }
            ProgressView().controlSize(.large)
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .show(let number):
            title("Tap this number on your other phone")
            Text(number)
                .font(.system(size: 52, weight: .semibold, design: .monospaced))
                .lineLimit(1)
                .minimumScaleFactor(0.6)
                .accessibilityIdentifier("shown-number")
            note(Self.gone)
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .pick(let numbers):
            // A computer shows one number. No name beside the numbers: whoever picked it could have
            // written a number into it.
            title("Which number does the computer show?")
            note("Tap the same one here. If you see none of these, tap Cancel.")
            choices(numbers, columns: 1)
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .confirming:
            if isNewPhone {
                ProgressView().controlSize(.large)
            } else {
                title("Now say yes on \(name)")
                note("Type y there.")
                ProgressView().controlSize(.large)
            }
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .digits(let digits):
            title("Type this on your computer")
            Text(digits)
                .font(.system(size: 64, weight: .semibold, design: .monospaced))
                .accessibilityIdentifier("digits")
            note("It asks for these two digits now.")
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .done(let added):
            // On a new phone the closing screen follows as soon as the account says so.
            if isNewPhone {
                ProgressView().controlSize(.large)
            } else {
                check
                title("\(added) is added")
            }
        case .failed(let text, let again):
            title(isNewPhone ? "Not let in" : "Not added")
            note(text)
            if again { Button("Try again", action: start).buttonStyle(.primary) }
            Button("Close") { dismiss() }.buttonStyle(.plainLink)
        }
    }

    /// Says what the person has just done on the other phone, since its name could be a lie.
    @ViewBuilder
    private func closing(_ other: String) -> some View {
        title("You let this phone in on \(other).")
        VStack(spacing: Space.s) {
            Button("Done") {
                // The computers that came with it arrive by themselves: none of them asks to be added now.
                model.offeredNow.formUnion(model.account.devices.filter(\.computer).map(\.id))
                model.core.confirmLetIn()
                answer = .done
            }
            .buttonStyle(.primary)
            .accessibilityIdentifier("done")
            Button("That wasn't me", action: reject).buttonStyle(.plainLink)
                .accessibilityIdentifier("not-me")
        }
        .settled()
    }

    @ViewBuilder
    private func answered(_ answer: Answer) -> some View {
        switch answer {
        case .done:
            check
            title("This phone can get in now")
        case .notMe:
            title("Everybody is signed out")
            note("Change your email password, then sign in again.")
            Button("Close") { dismiss() }.buttonStyle(.plainLink)
        case .signingOut:
            title("Nothing from that phone is used")
            note(unfinished)
            Button("Close") { dismiss() }.buttonStyle(.plainLink)
        }
    }

    /// Before anything happens: what is new, and one button that says what it does.
    @ViewBuilder
    private var offer: some View {
        if case .computer(let device) = request.kind {
            title("\(device.name) signed in")
            note("If \(device.name) shows no code, type \(Words.typed("kr pair")) there.")
            Button("Add \(device.name)", action: accept).buttonStyle(.primary)
                .accessibilityIdentifier("offer-add")
            Button("Not now") {
                model.decline(device.id)
                dismiss()
            }
            .buttonStyle(.plainLink)
            .accessibilityIdentifier("not-now")
        } else {
            ProgressView()
        }
    }

    private func choices(_ numbers: [String], columns: Int) -> some View {
        LazyVGrid(columns: Array(repeating: GridItem(spacing: Space.s), count: columns), spacing: Space.s) {
            ForEach(numbers, id: \.self) { number in
                Button {
                    tapped = true
                    joining?.pick(number: number)
                } label: {
                    Text(number)
                        .font(.system(columns == 1 ? .title : .title2, design: .monospaced).weight(.semibold))
                        .lineLimit(1)
                        .minimumScaleFactor(0.6)
                }
                .buttonStyle(CapsuleStyle(kind: .quiet, height: 64))
                .disabled(tapped)
                .accessibilityIdentifier("number")
            }
        }
        // A stray tap as they come up would be a guess.
        .settled()
    }

    private static let gone = "Lost that phone? Type \(Words.typed("kr pair")) on your computer and scan the code here."
    private static let strange =
        "Nothing was let in. If you didn't just sign in on another phone, somebody can read your email: change its password."

    private var check: some View {
        Image(systemName: "checkmark.circle.fill")
            .font(.system(size: 56))
            .foregroundStyle(Color.ok)
    }

    /// Once the person said yes, the sheet is theirs: an ask doesn't come up over the numbers.
    private func accept() {
        model.join?.offered = false
        start()
    }

    private func reject() {
        answering = true
        Task {
            do {
                try await model.core.rejectLetIn()
                answer = .notMe
            } catch {
                unfinished = Trouble.words(error)
                answer = .signingOut
            }
            answering = false
        }
    }

    private func remove(_ device: AccountDevice) {
        removing = true
        problem = nil
        Task {
            do {
                try await model.core.removeDevice(device: device.id)
                dismiss()
            } catch {
                problem = Trouble.words(error)
            }
            removing = false
        }
    }

    private var name: String {
        switch request.kind {
        case .computer(let device), .phone(let device): device.name
        case .waiting, .letIn: "your other phone"
        }
    }

    private func title(_ text: String) -> some View {
        Text(text).font(Type.askTitle).accessibilityAddTraits(.isHeader)
    }

    private func note(_ text: String) -> some View {
        Text(text).font(Type.second).foregroundStyle(.inkSecond)
    }

    private func start() {
        joining?.stop()
        attempt += 1
        tapped = false
        step = .connecting
        let mine = attempt
        let relay = JoinRelay { now in
            guard mine == attempt else { return }
            step = now
        }
        switch request.kind {
        case .computer(let device):
            model.offeredNow.insert(device.id)
            joining = model.core.addComputer(device: device.id, listener: relay)
        case .phone(let device):
            model.offeredNow.insert(device.id)
            joining = model.core.addPhone(device: device.id, listener: relay)
        case .waiting, .letIn: joining = model.core.waitToBeAdded(listener: relay)
        }
    }
}
