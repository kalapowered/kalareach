// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Adding a computer or a phone of the account: the other screen shows a number, the person taps the
// same one here. Also the other way round, when this is the new phone.

import SwiftUI

struct JoinSheet: View {
    let request: JoinRequest

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduce
    @State private var joining: Joining?
    @State private var step: JoinStep?
    /// Which try this is, so that a late word of an earlier one is not shown.
    @State private var attempt = 0
    @State private var tapped = false

    var body: some View {
        VStack(spacing: Space.l) {
            content
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: 520)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(.horizontal, Space.page)
        .padding(.vertical, Space.l)
        .presentationDetents(detents)
        .presentationDragIndicator(.visible)
        .presentationCornerRadius(Radius.sheet)
        .background(Color.sheet.ignoresSafeArea())
        .animation(Motion.either(Motion.quick, reduce: reduce), value: step)
        .onAppear {
            model.joinUp = true
            if !request.offered { start() }
        }
        .onDisappear {
            joining?.stop()
            model.comparing = false
            model.joinUp = false
        }
        .sensoryFeedback(.success, trigger: step) { _, now in
            if case .done = now { true } else { false }
        }
        .task(id: step) {
            guard case .done = step else { return }
            try? await Task.sleep(for: .seconds(1.6))
            dismiss()
        }
    }

    /// Numbers take the whole screen, so that no name behind them can be read beside them: one
    /// could have a number written into it.
    private var detents: Set<PresentationDetent> {
        switch step {
        case .pick, .confirming, .digits: [.large]
        default: [.medium, .large]
        }
    }

    @ViewBuilder
    private var content: some View {
        switch step {
        case nil:
            offer
        case .connecting:
            title(request.kind == .waiting ? "Open KalaReach on your other phone" : "Reaching \(other)")
            if request.kind == .waiting {
                note("It asks whether this phone is yours. Say yes there.")
            }
            ProgressView().controlSize(.large)
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .pick(let numbers):
            // A computer shows one number. Two phones show three each, with one in common. No name
            // beside the numbers: whoever picked it could have written a number into it.
            if case .computer = request.kind {
                title("Which number does the computer show?")
                note("Tap the same one here. If you see none of these, tap Cancel.")
            } else {
                title("Tap the number that both phones show")
                note("If no number is on both, tap Cancel.")
            }
            VStack(spacing: Space.s) {
                ForEach(numbers, id: \.self) { number in
                    Button {
                        tapped = true
                        joining?.pick(number: number)
                    } label: {
                        Text(number)
                            .font(.system(.title, design: .monospaced).weight(.semibold))
                    }
                    .buttonStyle(CapsuleStyle(kind: .quiet, height: 64))
                    .disabled(tapped)
                    .accessibilityIdentifier("number")
                }
            }
            // A stray tap as they come up would be the right one once in three.
            .settled()
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .confirming:
            if case .computer = request.kind {
                title("Now say yes on \(other)")
                note("Type y there.")
            } else {
                title("Now tap it on \(other)")
                note("The same number.")
            }
            ProgressView().controlSize(.large)
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .digits(let digits, let computer):
            title("Type this on \(computer)")
            Text(digits)
                .font(.system(size: 64, weight: .semibold, design: .monospaced))
                .accessibilityIdentifier("digits")
            note("It asks for these two digits now.")
            Button("Cancel") { dismiss() }.buttonStyle(.plainLink)
        case .done(let name):
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 56))
                .foregroundStyle(Color.ok)
            title(request.kind == .waiting ? "This phone can get in now" : "\(name) is added")
        case .failed(let text, let again):
            title("Not added")
            note(text)
            if again { Button("Try again", action: start).buttonStyle(.primary) }
            Button("Close") { dismiss() }.buttonStyle(.plainLink)
        }
    }

    /// Before anything happens: what is new, and one button that says what it does.
    @ViewBuilder
    private var offer: some View {
        switch request.kind {
        case .computer(let device):
            title("\(device.name) signed in")
            note("On \(device.name), type kr pair if it shows nothing. Then add it here.")
            Button("Add \(device.name)", action: accept).buttonStyle(.primary)
                .accessibilityIdentifier("offer-add")
            later(device.id)
        case .phone(let device):
            title("Is \(device.name) your new phone?")
            note("It gets into your computers if you say so. Have both phones in front of you.")
            Button("Yes, let it in", action: accept).buttonStyle(.primary)
                .accessibilityIdentifier("offer-add")
            later(device.id)
        case .waiting:
            ProgressView()
        }
    }

    /// Once the person said yes, the sheet is theirs: an ask doesn't come up over the numbers.
    private func accept() {
        model.join?.offered = false
        start()
    }

    private func later(_ device: String) -> some View {
        Button("Not now") {
            model.decline(device)
            dismiss()
        }
        .buttonStyle(.plainLink)
        .accessibilityIdentifier("not-now")
    }

    private var other: String {
        switch request.kind {
        case .computer(let device), .phone(let device): device.name
        case .waiting: "your other phone"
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
        model.comparing = true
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
        case .waiting: joining = model.core.waitToBeAdded(listener: relay)
        }
    }
}
