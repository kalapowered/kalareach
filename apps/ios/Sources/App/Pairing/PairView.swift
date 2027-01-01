// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The camera at once, with a field for the code below it. Progress shows in place, then the
// computer's name, then its sessions.

import AVFoundation
import SwiftUI

struct PairView: View {
    let request: PairingRequest

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduce
    @State private var typed = ""
    @State private var link: String?
    @State private var step: PairStep?
    @State private var failure: String?
    /// The computer didn't take the code, so the same one is no use a second time.
    @State private var badCode = false
    @State private var camera = AVCaptureDevice.authorizationStatus(for: .video)
    @State private var odd = false
    @State private var windows = false
    /// How much of the field belongs to a code that failed, once a new one is typed behind it.
    @State private var spent = 0
    /// The code was typed, so the screen stays as it was while it connects.
    @State private var byHand = false
    /// Closed while it was still pairing: the computer is listed, and nothing else moves.
    @State private var closed = false
    /// Paired, and iOS has never asked: the last page offers notifications. Here, and not as a sheet
    /// after this screen, which SwiftUI drops without a word while a screen is leaving.
    @State private var offering = false
    @FocusState private var focused: Bool
    /// Whether there is anything to paste, which can be asked without iOS asking the person.
    @State private var canPaste = UIPasteboard.general.hasStrings
    @Environment(\.scenePhase) private var phase
    @Environment(\.dynamicTypeSize) private var type

    private var busy: Bool { step != nil && failure == nil }
    private var typing: Bool { focused || byHand || link != nil }
    /// The code in what the field holds, without the dash or the link that it was copied with. The
    /// field itself is left alone: putting text into it while someone types loses keys.
    private var letters: String {
        var text = typed.dropFirst(spent).trimmingCharacters(in: .whitespacesAndNewlines)
        if text.lowercased().hasPrefix(Brand.pairScheme + ":") {
            text = String(text.drop { $0 != ":" }.dropFirst())
        }
        return String(text.filter { $0.isASCII && ($0.isLetter || $0.isNumber) }.prefix(8))
    }

    var body: some View {
        if offering {
            let offer = NotificationsOffer {
                model.offerAnswered()
                dismiss()
            }
            ViewThatFits(in: .vertical) {
                offer
                ScrollView { offer }
            }
            .frame(maxWidth: 520)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.ground.ignoresSafeArea())
        } else {
            pages
        }
    }

    private var pages: some View {
        VStack(spacing: 0) {
            HStack {
                RoundButton(symbol: "xmark", label: "Close") {
                    closed = true
                    dismiss()
                }
                    .accessibilityIdentifier("close-pairing")
                Spacer()
            }
            .padding(.horizontal, Space.s)
            // On an iPad the window's own buttons stand in this corner, where they would cover Close.
            .containerCornerOffset(.leading, sizeToFit: true)

            ScrollView {
                VStack(spacing: Space.l) {
                    heading
                    if let link {
                        fromLink(link)
                    } else {
                        if !typing { viewfinder.transition(.opacity) }
                        CodeSlots(typed: letters, focused: focused)
                            .overlay { field }
                        if notesBelow {
                            // Over the keyboard there is room for one of them: what went wrong comes first.
                            status
                            note
                        }
                        if typing, canPaste {
                            PasteButton(payloadType: String.self) { strings in
                                if let first = strings.first { onMain { typed = first } }
                            }
                            .buttonBorderShape(.capsule)
                            .controlSize(.large)
                            .tint(Color.sageFill)
                            .disabled(busy)
                        }
                        if focused, Scanner.hasCamera {
                            Button("Scan instead") {
                                focused = false
                                askForCamera()
                            }
                                .buttonStyle(.plainLink)
                        }
                    }
                    if !notesBelow { status }
                    // Another computer may have no kr yet, and then `kr pair` means nothing there.
                    if !model.machines.isEmpty, !typing, step == nil {
                        VStack(alignment: .leading, spacing: 0) {
                            Text(windows ? "New computer? Run this there first, in PowerShell" : "New computer? Run this there first")
                                .font(Type.secondStrong)
                                .fixedSize(horizontal: false, vertical: true)
                            InstallLine(windows: $windows)
                        }
                    }
                }
                .frame(maxWidth: 520)
                .frame(maxWidth: .infinity)
                .padding(.horizontal, Space.page)
                .padding(.bottom, Space.l)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if focused { digits }
        }
        .background(Color.ground.ignoresSafeArea())
        .animation(Motion.either(Motion.quick, reduce: reduce), value: typing)
        .onReceive(NotificationCenter.default.publisher(for: UIPasteboard.changedNotification)) { _ in
            canPaste = UIPasteboard.general.hasStrings
        }
        // Something copied in another app is there when this one comes back.
        .onChange(of: phase) { _, now in
            if now == .active { canPaste = UIPasteboard.general.hasStrings }
        }
        .onAppear(perform: begin)
        .sensoryFeedback(.success, trigger: step) { _, now in
            if case .done = now { true } else { false }
        }
        .sensoryFeedback(.error, trigger: failure) { _, now in now != nil }
    }

    private var heading: some View {
        VStack(spacing: Space.xs) {
            Text(link != nil ? "Pair this computer?" : typing || !Scanner.hasCamera ? "Type the code" : "Point the camera at the code")
                .font(Type.askTitle)
                .accessibilityAddTraits(.isHeader)
            if !notesBelow { note }
        }
        .multilineTextAlignment(.center)
    }

    /// With very large text and the keyboard up, the code that is typed has to stay in sight.
    private var notesBelow: Bool { type.isAccessibilitySize && typing && link == nil }

    private var note: some View {
        Text(link != nil
                ? "Only go on if this code is from your own computer."
                : typing || !Scanner.hasCamera
                    ? "The 8 characters on your computer's screen.\nIt connects by itself after the eighth."
                    : "To show a code, type \(Words.typed("kr pair")) on your computer.")
            .font(Type.second)
            .foregroundStyle(.inkSecond)
            .multilineTextAlignment(.center)
    }

    @ViewBuilder
    private var viewfinder: some View {
        ZStack {
            Color(white: 0.02)
            if !Scanner.hasCamera {
                Text("This device has no camera.\nType the code instead.")
                    .font(Type.second)
                    .foregroundStyle(.white.opacity(0.8))
                    .multilineTextAlignment(.center)
                    .padding(Space.l)
            } else if camera == .authorized {
                Scanner { found($0) }
                    .accessibilityLabel("Camera. Point it at the code on your computer.")
            } else if camera == .denied || camera == .restricted {
                VStack(spacing: Space.s) {
                    Text("The camera is off for KalaReach.")
                        .font(Type.second)
                        .foregroundStyle(.white.opacity(0.85))
                    Button("Open Settings") {
                        if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                    }
                    .buttonStyle(CapsuleStyle(kind: .primary, height: 40, wide: false))
                }
                .padding(Space.l)
            }
            Corners().stroke(.white.opacity(0.92), style: StrokeStyle(lineWidth: 4, lineCap: .round))
                .padding(Space.l)
                .allowsHitTesting(false)
        }
        .barSize()
        .aspectRatio(1, contentMode: .fit)
        .frame(maxWidth: 320, maxHeight: 320)
        .clipShape(RoundedRectangle(cornerRadius: 28, style: .continuous))
        .overlay(alignment: .bottom) {
            if odd {
                Text("That isn't a KalaReach code.")
                    .font(Type.noteStrong)
                    .foregroundStyle(.white)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, 6)
                    .background(.black.opacity(0.6), in: Capsule())
                    .barSize()
                    .padding(Space.s)
            }
        }
    }

    /// The real text field lies over the slots, so a tap on them brings the keyboard and paste works.
    private var field: some View {
        TextField("", text: $typed)
            .focused($focused)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .keyboardType(.asciiCapable)
            .foregroundStyle(.clear)
            .tint(.clear)
            .accessibilityLabel("Code, 8 characters")
            .accessibilityIdentifier("code-field")
            .disabled(busy)
            .frame(maxHeight: .infinity)
            .contentShape(Rectangle())
            // A code that failed is corrected where it stands: an edit takes the failure away, and the
            // eighth letter tries again. Characters typed behind it begin a new code, and the old one
            // is passed over, not taken out: putting text into the field loses keys.
            .onChange(of: typed) { old, new in
                if failure != nil, new.count > old.count, new.hasPrefix(old) {
                    spent = old.count
                } else if old.hasPrefix(new) {
                    spent = min(spent, new.count)
                } else if !new.hasPrefix(old) {
                    spent = 0
                }
            }
            .onChange(of: letters) { _, new in
                if failure != nil { (failure, step) = (nil, nil) }
                if new.count == 8, step == nil { pairTyped() }
            }
            .onChange(of: failure) { _, now in if now != nil, byHand { focused = true } }
            .onSubmit { if letters.count == 8 { pairTyped() } }
    }

    /// The digits, so that a code is typed without switching keyboards. No code has a zero.
    private var digits: some View {
        HStack(spacing: 6) {
            ForEach(1..<10, id: \.self) { digit in
                Button {
                    if letters.count < 8 || failure != nil { typed.append("\(digit)") }
                } label: {
                    Text("\(digit)")
                        .font(.title3)
                        .foregroundStyle(.ink)
                        .frame(maxWidth: .infinity, minHeight: 42)
                        .background(Color.keyCap, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                }
                .buttonStyle(PressStyle(scale: 0.92))
                .accessibilityIdentifier("digit-\(digit)")
            }
        }
        .disabled(busy)
        .barSize()
        .padding(.horizontal, 6)
        .padding(.vertical, 8)
        // One tray with the keyboard, and behind its rounded corners.
        .background {
            UnevenRoundedRectangle(topLeadingRadius: 28, topTrailingRadius: 28)
                .fill(Color.keyTray)
                .ignoresSafeArea(.keyboard, edges: .bottom)
        }
    }

    private func fromLink(_ link: String) -> some View {
        let code = String(link.drop { $0 != ":" }.dropFirst())
        return VStack(spacing: Space.m) {
            Text(code.count == 8 ? "\(code.prefix(4)) \(code.suffix(4))" : code)
                .font(.system(.title, design: .monospaced).weight(.bold))
                .textSelection(.enabled)
            Button("Pair this computer") { pair(link) }
                .buttonStyle(.primary)
                .disabled(busy)
                .accessibilityIdentifier("pair-link")
        }
    }

    @ViewBuilder
    private var status: some View {
        Group {
            if let failure {
                VStack(spacing: Space.xs) {
                    Text(failure)
                        .font(Type.secondStrong)
                        .foregroundStyle(.danger)
                        .multilineTextAlignment(.center)
                        .accessibilityIdentifier("pair-error")
                    Button("Try again") {
                        // A link brings the same code each time: a new one is scanned or typed.
                        if badCode { link = nil }
                        badCode = false
                        self.failure = nil
                        step = nil
                        typed = ""
                        byHand = false
                        focused = link == nil
                    }
                    .buttonStyle(.plainLink)
                }
            } else if let step {
                switch step {
                case .looking: QuietLine(text: "Looking for your computer", busy: true)
                case .connecting: QuietLine(text: "Connecting", busy: true)
                case .checking: QuietLine(text: "Checking the code", busy: true)
                case .done(_, let name):
                    Label("Paired with \(name)", systemImage: "checkmark.circle.fill")
                        .font(Type.name)
                        .foregroundStyle(.ok)
                        .accessibilityIdentifier("paired")
                }
            } else {
                Color.clear
            }
        }
        .frame(minHeight: 60)
    }

    private func begin() {
        switch request.start {
        case .typing:
            focused = true
        case .camera:
            if Scanner.hasCamera { askForCamera() } else { focused = true }
        case .link(let text):
            link = text
        }
    }

    private func askForCamera() {
        guard camera == .notDetermined else { return }
        Task {
            _ = await AVCaptureDevice.requestAccess(for: .video)
            camera = AVCaptureDevice.authorizationStatus(for: .video)
        }
    }

    private func pairTyped() {
        byHand = true
        pair(letters)
    }

    private func found(_ text: String) {
        guard step == nil, failure == nil else { return }
        guard text.lowercased().hasPrefix(Brand.pairScheme + ":") else {
            odd = true
            Task {
                try? await Task.sleep(for: .seconds(2))
                odd = false
            }
            return
        }
        pair(text)
    }

    private func pair(_ code: String) {
        guard !busy else { return }
        focused = false
        failure = nil
        step = .looking
        let core = model.core
        Task {
            do {
                let machine = try await core.pair(code: code, listener: PairRelay { new in
                    if failure == nil { step = new }
                    AccessibilityNotification.Announcement(Self.spoken(new)).post()
                })
                try? await Task.sleep(for: .milliseconds(900))
                finish(machine)
            } catch {
                failure = Trouble.words(error)
                if case Trouble.BadCode = error { badCode = true }
            }
        }
    }

    private static func spoken(_ step: PairStep) -> String {
        switch step {
        case .looking: "Looking for your computer"
        case .connecting: "Connecting"
        case .checking: "Checking the code"
        case .done(_, let name): "Paired with \(name)"
        }
    }

    /// The new computer's page comes up, where something can be started on it.
    private func finish(_ machine: String) {
        // Closed while it still paired, or taken away by a tapped notification: nothing moves under
        // the person.
        guard !closed, model.pairing?.id == request.id else { return }
        model.tab = .machines
        model.path = [.machine(machine)]
        guard model.mayOffer else { return dismiss() }
        withAnimation(Motion.either(Motion.quick, reduce: reduce)) { offering = true }
    }
}

/// Eight places in two groups of four.
private struct CodeSlots: View {
    let typed: String
    let focused: Bool

    var body: some View {
        let chars = Array(typed)
        HStack(spacing: 5) {
            ForEach(0..<8, id: \.self) { i in
                if i == 4 {
                    Capsule().fill(Color.line).frame(width: 10, height: 2)
                }
                VStack(spacing: 6) {
                    Text(i < chars.count ? String(chars[i]) : " ")
                        .font(.system(.title, design: .monospaced).weight(.bold))
                        .lineLimit(1)
                        .minimumScaleFactor(0.5)
                    Capsule()
                        .fill(i < chars.count ? Color.ink : (focused && i == chars.count ? Color.sage : Color.line))
                        .frame(height: 2)
                }
                .frame(maxWidth: 34)
            }
        }
        .frame(minHeight: 56)
        .accessibilityHidden(true)
    }
}

/// The four corners of the place where the code goes.
private struct Corners: Shape {
    func path(in r: CGRect) -> Path {
        var p = Path()
        let arm: CGFloat = 40, radius: CGFloat = 22
        for (x, y, dx, dy) in [(r.minX, r.minY, 1.0, 1.0), (r.maxX, r.minY, -1.0, 1.0),
                               (r.minX, r.maxY, 1.0, -1.0), (r.maxX, r.maxY, -1.0, -1.0)] {
            p.move(to: CGPoint(x: x, y: y + arm * dy))
            p.addLine(to: CGPoint(x: x, y: y + radius * dy))
            p.addQuadCurve(to: CGPoint(x: x + radius * dx, y: y), control: CGPoint(x: x, y: y))
            p.addLine(to: CGPoint(x: x + arm * dx, y: y))
        }
        return p
    }
}

/// Asked once, after the first computer: why, then the system's own question.
struct NotificationsOffer: View {
    /// Answered, whatever it was.
    let done: () -> Void

    var body: some View {
        VStack(spacing: Space.m) {
            Image(systemName: "bell.badge")
                .font(.system(size: 34, weight: .medium))
                .foregroundStyle(.amberText)
                .padding(.top, Space.l)
            Text("Answer from your lock screen")
                .font(Type.machineName)
                .multilineTextAlignment(.center)
            Text("KalaReach can tell you when something on your computer waits for you, so you can allow or deny it there.")
                .font(Type.second)
                .foregroundStyle(.inkSecond)
                .multilineTextAlignment(.center)
            VStack(spacing: 0) {
                Button("Turn on notifications") {
                    Task {
                        await Notifications.ask()
                        done()
                    }
                }
                .buttonStyle(.primary)
                .accessibilityIdentifier("allow-notifications")
                Button("Not now", action: done)
                    .buttonStyle(.plainLink)
                    .accessibilityIdentifier("not-now")
            }
        }
        .padding(.horizontal, Space.page)
        .padding(.bottom, Space.s)
        .fixedSize(horizontal: false, vertical: true)
    }
}
