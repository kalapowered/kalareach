// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The bar while a program asks for a password: dots, no suggestions, and nothing kept. What is typed
// goes to that program only; it is no message, so nothing shows it as being sent.

import SwiftUI

struct PasswordBar: View {
    let store: ConversationStore
    /// The number of the question, which the answer names.
    let question: UInt64
    /// Whether the keyboard is up.
    @Binding var typing: Bool

    @Environment(AppModel.self) private var model
    @State private var words = ""
    @State private var sending = false
    @FocusState private var focused: Bool

    private var ready: Bool { !words.isEmpty && !sending }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xxs) {
            Text("Asks for a password. It isn't saved.")
                .font(Type.note)
                .barSize()
                .foregroundStyle(.inkSecond)
                .padding(.horizontal, Space.m)
            HStack(spacing: Space.xxs) {
                Image(systemName: "lock")
                    .foregroundStyle(.inkThird)
                    .accessibilityHidden(true)
                SecureField("Password", text: $words)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .submitLabel(.send)
                    .focused($focused)
                    .onSubmit(send)
                    .accessibilityIdentifier("password-field")
                sendButton
            }
            .padding(.leading, Space.m)
            .padding(.trailing, 2)
            .frame(minHeight: 44)
            .background(Color.surface, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
            .overlay {
                RoundedRectangle(cornerRadius: 22, style: .continuous).strokeBorder(Color.line, lineWidth: 0.66)
            }
        }
        .padding(.horizontal, Space.s)
        // A keyboard that was up for the command stays up for its password.
        .onAppear { focused = typing }
        .onChange(of: focused) { _, focused in typing = focused }
        .onChange(of: typing) { _, typing in focused = typing }
        // The bar goes when it is answered, here or at the computer. A keyboard that stayed up
        // would type the rest into the message field, which keeps what it is given.
        .onDisappear { typing = false }
    }

    private var sendButton: some View {
        Button(action: send) {
            Image(systemName: "arrow.up")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(ready ? Color.onSage : Color.inkThird)
                .frame(width: 34, height: 34)
                .background(ready ? Color.sageFill : Color.fill, in: Circle())
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(PressStyle(scale: 0.92))
        .disabled(!ready)
        .animation(Motion.fade, value: ready)
        .accessibilityLabel("Send password")
        .accessibilityIdentifier("send-password")
    }

    private func send() {
        guard ready else { return }
        let text = words
        words = ""
        sending = true
        let (core, ref, question) = (model.core, store.ref, question)
        model.attempt {
            defer { sending = false }
            try await core.password(machine: ref.machine, session: ref.session, prompt: question, text: text)
        }
    }
}
