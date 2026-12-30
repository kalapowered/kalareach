// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The whole screen for the terminal, with the keys a phone keyboard lacks above the keyboard.

import SwiftUI

struct TerminalPane: View {
    let ref: SessionRef
    let session: Session?

    @Environment(AppModel.self) private var model
    @Environment(\.openURL) private var openURL
    @AppStorage(TerminalText.key) private var textSize = TerminalText.usual
    @State private var terminal: TerminalController?

    var body: some View {
        VStack(spacing: 0) {
            if let terminal {
                TerminalSurface(controller: terminal, size: terminal.size ?? session?.size, textSize: textSize)
                    .padding(.top, 4)
                ProblemLine()
                KeyRow(terminal: terminal, session: session)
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
            }
        }
        .onDisappear { terminal?.stop() }
    }
}
