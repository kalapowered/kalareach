// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftTerm
import SwiftUI

/// The system's own Paste goes the same way as the key row's. A tap on an address opens it: SwiftTerm
/// only does so for an address a program marked as a link, or one a pointer rests on.
final class PhoneTerminalView: TerminalView, UIGestureRecognizerDelegate {
    var pasting: () -> Void = {}
    var tapped: (URL) -> Void = { _ in }
    override func paste(_ sender: Any?) { pasting() }

    override init(frame: CGRect) {
        super.init(frame: frame)
        let tap = UITapGestureRecognizer(target: self, action: #selector(address))
        tap.cancelsTouchesInView = false
        tap.delegate = self
        addGestureRecognizer(tap)
    }

    required init?(coder: NSCoder) { nil }

    // While text is selected, a tap and a drag are for the selection, also where the program takes
    // the mouse: SwiftTerm would send it the tap, and its pan for the mouse, which was there first,
    // would take the drag from its pan for the selection.
    override func selectionChanged(source: Terminal) {
        super.selectionChanged(source: source)
        allowMouseReporting = !hasActiveSelection
    }

    private weak var selectionPan: UIGestureRecognizer?

    override func addGestureRecognizer(_ gesture: UIGestureRecognizer) {
        super.addGestureRecognizer(gesture)
        // A pan that comes while text is selected is the selection's.
        guard gesture is UIPanGestureRecognizer, hasActiveSelection else { return }
        selectionPan = gesture
        for other in gestureRecognizers ?? [] where other !== gesture && other !== panGestureRecognizer {
            (other as? UIPanGestureRecognizer)?.require(toFail: gesture)
        }
    }

    // Output can take the selection away and leave its pan, which must not hold the mouse's then.
    override func gestureRecognizerShouldBegin(_ gesture: UIGestureRecognizer) -> Bool {
        gesture === selectionPan ? hasActiveSelection : super.gestureRecognizerShouldBegin(gesture)
    }

    // With a hardware keyboard Option is Meta, as in a Mac terminal that is set so. SwiftTerm, told
    // to leave Option alone, sends the word keys for Option with an arrow and types the keyboard
    // layout's character for Option with any other key. What that leaves out is here. A program that
    // asked for the longer key codes gets these bytes too: Claude Code, Codex and OpenCode take them,
    // and SwiftTerm has no longer code of its own for Return.
    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var rest = presses
        for press in presses {
            guard let key = press.key else { continue }
            if key.modifierFlags.contains(.command), key.charactersIgnoringModifiers == "k" {
                // The screen is the program's, and Ctrl+L clears it. What scrolled off is this phone's.
                feed(text: "\u{1B}[3J")
            } else if let bytes = meta(key) {
                send(data: bytes[...])
            } else {
                continue
            }
            rest.remove(press)
        }
        if !rest.isEmpty { super.pressesBegan(rest, with: event) }
    }

    private func meta(_ key: UIKey) -> [UInt8]? {
        let held = key.modifierFlags
        guard held.contains(.alternate), !held.contains(.command) else { return nil }
        let escape: UInt8 = 0x1B
        let longerCodes = !getTerminal().keyboardEnhancementFlags.isEmpty
        switch key.keyCode {
        case .keyboardDeleteOrBackspace: return [escape, held.contains(.control) ? 0x08 : 0x7F]
        case .keyboardReturnOrEnter: return [escape, 0x0D]
        // SwiftTerm sends the word keys itself, and repeats them while held, except with the longer
        // codes, where it drops Option from every arrow. Codex takes a queued message back with
        // Option and the up arrow.
        case .keyboardLeftArrow where longerCodes: return [escape, UInt8(ascii: "b")]
        case .keyboardRightArrow where longerCodes: return [escape, UInt8(ascii: "f")]
        case .keyboardUpArrow where longerCodes: return Array("\u{1B}[1;3A".utf8)
        case .keyboardDownArrow where longerCodes: return Array("\u{1B}[1;3B".utf8)
        default: break
        }
        // Letters, digits and signs.
        let code = key.keyCode.rawValue
        guard (0x04...0x27).contains(code) || (0x2D...0x38).contains(code) || code == 0x64,
              let plain = key.charactersIgnoringModifiers.unicodeScalars.first, plain.isASCII
        else { return nil }
        if held.contains(.control) {
            return [escape, TerminalController.control(UInt8(plain.value))]
        }
        // A German or Swiss keyboard makes @, |, [ and \ with Option, and other layouts make letters
        // with it: those are typed. An English one makes signs that few want at a prompt.
        if key.characters.unicodeScalars.first?.isASCII == true { return nil }
        guard textInputMode?.primaryLanguage?.hasPrefix("en") ?? true else { return nil }
        return [escape] + [UInt8](key.charactersIgnoringModifiers.utf8)
    }

    @objc private func address(_ tap: UITapGestureRecognizer) {
        let terminal = getTerminal()
        let all = getOptimalFrameSize().size
        guard all.width > 0, all.height > 0 else { return }
        let point = tap.location(in: self)
        let cell = Position(
            col: Int(point.x / (all.width / CGFloat(terminal.cols))),
            row: Int(point.y / (all.height / CGFloat(terminal.rows))))
        // Marked links are SwiftTerm's own to open.
        guard let found = terminal.link(at: .buffer(cell), mode: .explicitAndImplicit),
              found != terminal.link(at: .buffer(cell), mode: .explicitOnly),
              let url = URL(string: found.contains("://") ? found : "http://\(found)")
        else { return }
        tapped(url)
    }

    func gestureRecognizer(
        _ gesture: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer
    ) -> Bool { true }
}
