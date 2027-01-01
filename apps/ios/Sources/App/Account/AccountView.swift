// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Signing in with a mailed code, and what is on the account.

import SwiftUI

struct AccountView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.colorScheme) private var look
    @State private var email = ""
    @State private var code = ""
    /// The address that a code went to.
    @State private var mailed: String?
    @State private var busy = false
    @State private var problem: String?
    @State private var join: JoinRequest?
    @State private var removing: AccountDevice?
    /// The address of a full account that the code was right for.
    @State private var full: String?
    @FocusState private var typing: Bool

    var body: some View {
        List {
            Group {
                if let warning = model.account.warning {
                    Section {
                        Label(warning, systemImage: "exclamationmark.triangle")
                        Button("Hide this") {
                            model.core.dismissWarning()
                            model.warned = false
                        }
                        .accessibilityIdentifier("hide-warning")
                    }
                }
                if let address = model.account.email {
                    signedIn(address)
                } else {
                    signedOut
                    stillToHear
                }
            }
            .cardRows()
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(Color.ground)
        .navigationTitle("Account")
        .navigationBarTitleDisplayMode(.inline)
        .sheet(item: $join) { request in
            JoinSheet(request: request).environment(model).tint(Color.sageText)
        }
        // Seen here, so it doesn't bring the page up again.
        .onChange(of: model.account.warning, initial: true) { _, warning in
            if warning != nil { model.warned = true }
        }
        // While this page is up, it is here that the closing screen has to come.
        .onChange(of: model.account.letIn, initial: true) { _, letIn in
            if letIn != nil, join == nil { join = JoinRequest(kind: .letIn) }
        }
        .alert(
            "This account is full",
            isPresented: Binding(get: { full != nil }, set: { if !$0 { full = nil } }),
            presenting: full
        ) { address in
            Button("Sign the others out", role: .destructive) { signIn(address, alone: true) }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("Sign everything else out and carry on here? The others each need a new code by email to sign in again.")
        }
        // A sheet that asks for something doesn't rise over the keyboard.
        .onChange(of: typing) { _, typing in model.typing = typing }
        // Not while somebody signs in or lets something in, and not before there is a computer: no question can
        // wait then, and the tap leads here.
        .clears {
            removing = nil
            let signsIn = !model.signedIn && (mailed != nil || !email.isEmpty)
            if model.hasMachines, join == nil, !signsIn { model.accountSheet = false }
        }
        .onAppear { model.accountShown = true }
        .onDisappear {
            model.typing = false
            if join == nil { model.accountClosed() }
        }
    }

    private func removal(_ device: AccountDevice) -> String {
        device.computer
            ? "Remove \(device.name)? It leaves your account and this phone."
            : "Remove \(device.name)? It leaves your account, and your computers stop letting it in."
    }

    @ViewBuilder
    private var signedOut: some View {
        Section {
            if let mailed {
                TextField("6-digit code", text: $code)
                    .keyboardType(.numberPad)
                    .textContentType(.oneTimeCode)
                    .font(Type.mono)
                    .codeSize()
                    .focused($typing)
                    .accessibilityIdentifier("account-code")
                wrong
                Button("Sign in") { signIn(mailed) }
                    .disabled(busy || code.filter(\.isNumber).count < 6)
                    .accessibilityIdentifier("sign-in")
                Button("Start again") {
                    self.mailed = nil
                    code = ""
                    problem = nil
                }
            } else {
                TextField("Email address", text: $email)
                    .keyboardType(.emailAddress)
                    .textContentType(.emailAddress)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($typing)
                    .submitLabel(.send)
                    .onSubmit(send)
                    .accessibilityIdentifier("account-email")
                wrong
                Button("Send me a code", action: send)
                    .disabled(busy || !email.contains("@"))
                    .accessibilityIdentifier("send-code")
            }
        } header: {
            SectionTitle(mailed.map { "We sent a code to \($0)" } ?? "Sign in").asWritten()
        } footer: {
            Text("On your computer, type \(Words.typed("kr sign-in")) and use the same address. The computer then shows up here.")
                .font(Type.note)
                .foregroundStyle(.inkSecond)
        }
    }

    /// Under the field: further down the keyboard would cover it.
    @ViewBuilder
    private var wrong: some View {
        if let problem { Text(problem).font(Type.second).foregroundStyle(.danger) }
    }

    @ViewBuilder
    private func signedIn(_ address: String) -> some View {
        Section {
            Text(address).asWritten()
        } header: {
            SectionTitle("Signed in as")
        }
        stillToHear
        if model.account.signingOut {
            Section {
                Text("Everybody is signed out as soon as this phone can reach KalaReach. Change your email password.")
                    .foregroundStyle(.inkSecond)
            }
        } else {
            lists
        }
    }

    /// The computers and phones on the account, and the way out of it.
    @ViewBuilder
    private var lists: some View {
        let computers = model.account.devices.filter(\.computer)
        Section {
            if computers.isEmpty {
                Text(model.account.looking ? "Looking for your computer" : "None yet. Type \(Words.typed("kr sign-in")) on your computer.")
                    .foregroundStyle(.inkSecond)
            }
            ForEach(computers) { device in row(device) }
        } header: {
            SectionTitle("Computers")
        }
        let phones = model.account.devices.filter { !$0.computer }
        if !phones.isEmpty {
            Section {
                ForEach(phones) { device in row(device) }
                if model.hasOlderPhone, !model.hasMachines || !model.newComputers.isEmpty {
                    Button("Ask your other phone to add this one") { join = JoinRequest(kind: .waiting) }
                        .accessibilityIdentifier("wait-to-be-added")
                }
            } header: {
                SectionTitle("Other phones")
            }
        }
        Section {
            AccountEnd()
        } footer: {
            VStack(alignment: .leading, spacing: Space.xs) {
                if let problem { Text(problem).foregroundStyle(.danger) }
                Text("The computers you added stay on this phone. To take one off, remove it above.")
                    .foregroundStyle(.inkSecond)
            }
            .font(Type.note)
        }
    }

    /// Signed in or not: the computers that a removed phone can still get into.
    @ViewBuilder
    private var stillToHear: some View {
        if !model.account.waiting.isEmpty {
            Section {
                ForEach(model.account.waiting, id: \.self) { left in
                    switch left.how {
                    case .coming:
                        Text("\(left.phone) can still get into \(left.computer).")
                            .foregroundStyle(.inkSecond)
                    case .off:
                        Text("\(left.phone) can still get into \(left.computer). That stops when \(left.computer) is online.")
                            .foregroundStyle(.inkSecond)
                    case .byHand:
                        Label(
                            "To remove \(left.phone) from \(left.computer), type \(Words.typed("kr remove")) there.",
                            systemImage: "exclamationmark.triangle")
                    case .again:
                        Text("\(left.computer) still lets \(left.phone) in. Type \(Words.typed("kr remove")) there if it should go.")
                        Button("Hide this") { model.core.hideWaiting(line: left) }
                    }
                }
            }
        }
    }

    private func row(_ device: AccountDevice) -> some View {
        Beside(alignment: .center) {
            VStack(alignment: .leading, spacing: 2) {
                Text(device.name)
                if device.here { Text("Added").font(Type.note).foregroundStyle(.inkThird) }
                if !device.getsInto.isEmpty {
                    // Cut to nothing for the measure, so that only the name decides where the button goes.
                    Text("Can get into \(device.getsInto.formatted(.list(type: .and)))")
                        .font(Type.note).foregroundStyle(.inkSecond)
                        .frame(idealWidth: 0, maxWidth: .infinity, alignment: .leading)
                }
            }
        } second: {
            if device.heldBack {
                Text("Wait a few minutes").font(Type.note).foregroundStyle(.inkThird)
            } else if !device.here, device.computer || device.newer {
                Button("Add") { join = JoinRequest(kind: device.computer ? .computer(device) : .phone(device)) }
                    // In the dark the quiet one has nearly the colour of the row.
                    .buttonStyle(CapsuleStyle(kind: look == .dark ? .strong : .quiet, height: 44, wide: false))
                    .accessibilityLabel("Add \(device.name)")
                    .accessibilityIdentifier("add-\(device.name)")
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            Button("Remove") { removing = device }.tint(Color.danger)
        }
        .contextMenu {
            Button("Remove", systemImage: "trash", role: .destructive) { removing = device }
        }
        // On the row itself, because the question points at what it hangs on.
        .confirmationDialog(
            removal(device),
            isPresented: Binding(get: { removing?.id == device.id }, set: { if !$0 { removing = nil } }),
            titleVisibility: .visible
        ) {
            Button("Remove", role: .destructive) { run { try await model.core.removeDevice(device: device.id) } }
        }
    }

    private func send() {
        let address = email.trimmingCharacters(in: .whitespaces).lowercased()
        guard address.contains("@"), !busy else { return }
        run {
            try await model.core.sendCode(email: address)
            mailed = address
            typing = true
        }
    }

    private func signIn(_ address: String, alone: Bool = false) {
        run {
            do {
                let account = alone
                    ? try await model.core.signInAlone(email: address, code: code)
                    : try await model.core.signIn(email: address, code: code)
                mailed = nil
                code = ""
                // A new phone beside an older one waits for it straight away.
                if account.hasOlderPhone, !model.hasMachines { join = JoinRequest(kind: .waiting) }
            } catch Trouble.Full {
                full = address
            }
        }
    }

    private func run(_ work: @escaping @MainActor () async throws -> Void) {
        busy = true
        problem = nil
        Task {
            do { try await work() } catch { problem = Trouble.words(error) }
            busy = false
        }
    }
}

/// Sign out and Delete account, side by side, at the end of the account page.
struct AccountEnd: View {
    @Environment(AppModel.self) private var model
    @State private var busy = false
    @State private var deleting = false
    @State private var problem: String?

    var body: some View {
        Button("Sign out") { run { try await model.core.signOut() } }
            .disabled(busy)
            .accessibilityIdentifier("sign-out")
        Button("Delete account", role: .destructive) { deleting = true }
            .disabled(busy)
            .accessibilityIdentifier("delete-account")
            .confirmationDialog(
                "Delete your account? Our server forgets your address and the list of your devices. What you added keeps working.",
                isPresented: $deleting, titleVisibility: .visible
            ) {
                Button("Delete account", role: .destructive) { run { try await model.core.deleteAccount() } }
            }
            .clears { deleting = false }
        if let problem { Text(problem).font(Type.note).foregroundStyle(.danger) }
    }

    private func run(_ work: @escaping @MainActor () async throws -> Void) {
        busy = true
        problem = nil
        Task {
            do { try await work() } catch { problem = Trouble.words(error) }
            busy = false
        }
    }
}

/// The account page on its own, from the first screen.
struct AccountSheet: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            AccountView()
                .toolbar {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("Done") { dismiss() }.accessibilityIdentifier("account-done")
                    }
                }
        }
    }
}
