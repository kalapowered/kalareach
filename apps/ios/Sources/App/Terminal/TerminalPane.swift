// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The whole screen for the terminal, with the keys a phone keyboard lacks above the keyboard.

import SwiftUI

struct TerminalPane: View {
    let ref: SessionRef
    let session: Session?

    @Environment(AppModel.self) private var model
    @Environment(\.openURL) private var openURL
    @Environment(\.colorScheme) private var phone
    @AppStorage(TerminalText.key) private var textSize = TerminalText.usual
    @State private var terminal: TerminalController?

    var body: some View {
        VStack(spacing: 0) {
            if let terminal {
                TerminalSurface(
                    controller: terminal, size: terminal.size ?? session?.size, textSize: textSize, keyboard: phone)
                    .padding(.top, 4)
                    .background(Color.tty)
                    // As light or dark as the program was told, which chose its colours for that.
                    .environment(\.colorScheme, session?.dark.map { $0 ? .dark : .light } ?? phone)
                ProblemLine()
                KeyRow(terminal: terminal)
            } else {
                Color.clear
            }
        }
        .background(Color.tty)
        .onAppear {
            terminal?.resume()
            if terminal == nil {
                terminal = TerminalController(core: model.core, ref: ref) { model.problem = $0 } open: { openURL($0) }
                terminal?.reachable = { [model, ref] in model.card(ref.machine)?.link.isConnected == true }
                terminal?.agentScroll = { [model, ref] in
                    let sessions = model.card(ref.machine)?.sessions
                    guard let front = sessions?.first(where: { $0.id == ref.session && $0.isAgent })?.front
                    else { return nil }
                    return { model.core.scroll(machine: ref.machine, session: ref.session, front: front, rows: $0) }
                }
            }
        }
        .onDisappear { terminal?.stop() }
        #if DEBUG
        // A test can't dictate. Some seconds after Ctrl is armed, its words come in as one piece
        // through the keyboard's own door.
        .task(id: terminal == nil) {
            let arguments = ProcessInfo.processInfo.arguments
            guard let terminal, let i = arguments.firstIndex(of: "-dictate"), i + 1 < arguments.count else { return }
            while terminal.ctrl == .off, !Task.isCancelled { try? await Task.sleep(for: .milliseconds(100)) }
            try? await Task.sleep(for: .seconds(5))
            if !Task.isCancelled { terminal.view.insertText(arguments[i + 1]) }
        }
        #endif
    }
}
