// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One session's terminal on this phone: SwiftTerm draws what the machine sends, and what the person
// types goes back. The phone never answers the program's questions to the terminal; the machine does.

import SwiftTerm
import SwiftUI

@MainActor @Observable
final class TerminalController {
    enum Stick: Equatable { case off, once, locked }

    let ref: SessionRef
    private(set) var ctrl = Stick.off
    private(set) var alt = Stick.off
    /// The size the session has now, from the machine.
    private(set) var size: TermSize?
    @ObservationIgnored let view = PhoneTerminalView(frame: .zero)
    @ObservationIgnored private var remote: RemoteTerminal?
    @ObservationIgnored private let core: any CoreProtocol
    @ObservationIgnored private var feeding = false
    /// A new size whose fresh screen is on its way, and whether the old one is to be wiped for it.
    @ObservationIgnored private var coming: TermSize?
    @ObservationIgnored private var wiping = false
    @ObservationIgnored private var drawn = false
    @ObservationIgnored private var delegate: Delegate?
    @ObservationIgnored private var fits = TermSize(cols: 0, rows: 0)
    @ObservationIgnored private var lastTap: (key: String, at: Date)?
    /// Says something to the person.
    @ObservationIgnored fileprivate let tell: (String) -> Void
    /// Opens an address that was tapped in the output.
    @ObservationIgnored fileprivate let open: (URL) -> Void
    /// Lays the emulator out at a new size at once: what is drawn next is made for it.
    @ObservationIgnored var resized: (TermSize) -> Void = { _ in }
    /// Something was drawn, which may reach further down the screen than before.
    @ObservationIgnored var showed: () -> Void = {}
    /// The computer can be reached. What is pressed while it can't would run later, unseen.
    @ObservationIgnored var reachable: () -> Bool = { true }

    /// The rows down to the last one in use: the cursor's, or the last with text on it.
    var rowsInUse: Int {
        let terminal = view.getTerminal()
        let cursor = terminal.getCursorLocation().y
        let last = stride(from: terminal.rows - 1, to: cursor, by: -1).first { row in
            let text = terminal.getLine(row: row)?.translateToString(trimRight: true) ?? ""
            return text.contains { $0 != " " && $0 != "\0" }
        }
        return min((last ?? cursor) + 1, terminal.rows)
    }

    init(
        core: any CoreProtocol, ref: SessionRef, tell: @escaping (String) -> Void, open: @escaping (URL) -> Void
    ) {
        self.tell = tell
        self.open = open
        self.core = core
        self.ref = ref
        let delegate = Delegate(self)
        self.delegate = delegate
        view.terminalDelegate = delegate
        view.pasting = { [weak self] in self?.paste() }
        view.tapped = { [weak self] url in if url.opensOutside { self?.open(url) } }
        view.inputAccessoryView = nil
        view.keyboardAppearance = .default
        view.allowMouseReporting = true
        // A blinking cursor is motion that never stops.
        view.getTerminal().setCursorStyle(.steadyBlock)
        view.accessibilityIdentifier = "terminal"
    }

    /// Connects once the view knows what size would fit.
    func start(fits: TermSize) {
        let same = self.fits == fits
        self.fits = fits
        if let remote {
            if !same { remote.fits(size: fits) }
        } else {
            remote = core.terminal(
                machine: ref.machine, session: ref.session, fits: fits, screen: Screen(self))
        }
    }

    func stop() {
        remote?.stop()
        remote = nil
    }

    /// Connects again when the screen comes back after another one covered it.
    func resume() {
        if fits.cols > 0 { start(fits: fits) }
    }

    /// The new size, the wipe and the fresh screen all happen in one turn, so that no cut or empty
    /// frame shows.
    fileprivate func draw(_ bytes: Data) {
        if let coming {
            self.coming = nil
            layOut(coming)
        }
        if wiping {
            wiping = false
            feed(Data("\u{1B}c".utf8))
            view.getTerminal().setCursorStyle(.steadyBlock)
        }
        feed(bytes)
        drawn = true
        showed()
    }

    /// The core draws after every clear.
    fileprivate func clear() { wiping = true }

    /// Once something shows, a new width or fewer rows come right before a fresh screen.
    fileprivate func sized(_ new: TermSize) {
        if drawn, let size, new.cols != size.cols || new.rows < size.rows {
            coming = new
        } else {
            coming = nil
            layOut(new)
        }
    }

    private func layOut(_ new: TermSize) {
        guard size != new else { return }
        size = new
        resized(new)
    }

    private func feed(_ bytes: Data) {
        feeding = true
        view.feed(byteArray: [UInt8](bytes)[...])
        feeding = false
    }

    /// From SwiftTerm: keys of the system keyboard, pasted text and mouse events.
    fileprivate func typed(_ data: ArraySlice<UInt8>) {
        // Whatever the emulator says while it reads output answers a question the machine already
        // answered.
        guard !feeding, reachable() else { return }
        var bytes = [UInt8](data)
        // Text that a keyboard puts in as one piece, as dictation does, goes as a paste does: typed as
        // it stands, each of its lines would run. Option with Return is the one key of this shape.
        if bytes.count > 1, bytes != [0x1B, 0x0D], bytes.contains(where: { $0 == 0x0A || $0 == 0x0D }) {
            return paste(String(decoding: bytes, as: UTF8.self))
        }
        if ctrl != .off, bytes.count == 1 { bytes = [Self.control(bytes[0])] }
        if alt != .off { bytes.insert(0x1B, at: 0) }
        release()
        remote?.typeIn(bytes: Data(bytes))
    }

    private func release() {
        if ctrl == .once { ctrl = .off }
        if alt == .once { alt = .off }
    }

    private static func control(_ byte: UInt8) -> UInt8 {
        switch byte {
        case UInt8(ascii: "a")...UInt8(ascii: "z"), UInt8(ascii: "A")...UInt8(ascii: "Z"): byte & 0x1F
        case UInt8(ascii: " "), UInt8(ascii: "@"), UInt8(ascii: "2"): 0
        case UInt8(ascii: "["): 27
        case UInt8(ascii: "\\"): 28
        case UInt8(ascii: "]"): 29
        case UInt8(ascii: "^"), UInt8(ascii: "6"): 30
        case UInt8(ascii: "_"), UInt8(ascii: "/"), UInt8(ascii: "-"): 31
        case UInt8(ascii: "?"): 127
        default: byte
        }
    }

    // MARK: The key row

    /// A tap sticks a modifier for one key, a second tap at once locks it, and a third lets go.
    func tap(ctrl isCtrl: Bool) {
        let key = isCtrl ? "ctrl" : "alt"
        let double = lastTap.map { $0.key == key && Date.now.timeIntervalSince($0.at) < 0.4 } ?? false
        lastTap = (key, .now)
        let now = isCtrl ? ctrl : alt
        let next: Stick = switch now {
        case .off: .once
        case .once: double ? .locked : .off
        case .locked: .off
        }
        if isCtrl { ctrl = next } else { alt = next }
    }

    func press(_ text: String) {
        typed(ArraySlice(Array(text.utf8)))
    }

    /// The keys that move the cursor. Home and End are sent the same way as the arrows.
    enum Arrow: String {
        case up = "A", down = "B", right = "C", left = "D", home = "H", end = "F"

        /// What the computer calls it when it presses it in a full-screen program.
        var key: String { "\(self)" }
    }

    func press(_ arrow: Arrow) {
        guard reachable() else { return }
        let modifier = 1 + (alt != .off ? 2 : 0) + (ctrl != .off ? 4 : 0)
        let sequence: String
        if modifier > 1 {
            sequence = "\u{1B}[1;\(modifier)\(arrow.rawValue)"
        } else {
            sequence = (view.getTerminal().applicationCursor ? "\u{1B}O" : "\u{1B}[") + arrow.rawValue
        }
        release()
        remote?.typeIn(bytes: Data(sequence.utf8))
    }

    func paste() {
        guard reachable(), let pasted = UIPasteboard.general.string else { return }
        paste(pasted)
    }

    private func paste(_ pasted: String) {
        // A control character in pasted text could end the paste and type a command of its own.
        let text = safePaste(text: pasted)
        guard !text.isEmpty else { return }
        let bracketed = view.getTerminal().bracketedPasteMode
        let body = bracketed ? "\u{1B}[200~\(text)\u{1B}[201~" : text
        remote?.typeIn(bytes: Data(body.utf8))
    }

    /// The core draws from its own thread and waits until the bytes are on screen, so a slow phone
    /// slows the output down instead of piling it up.
    private final class Screen: TerminalScreen, @unchecked Sendable {
        private weak var controller: TerminalController?

        @MainActor
        init(_ controller: TerminalController) { self.controller = controller }

        private func onScreen(_ work: @MainActor (TerminalController) -> Void) {
            if Thread.isMainThread {
                MainActor.assumeIsolated { if let controller { work(controller) } }
            } else {
                DispatchQueue.main.sync {
                    MainActor.assumeIsolated { if let controller { work(controller) } }
                }
            }
        }

        func clear() { onScreen { $0.clear() } }
        func draw(bytes: Data) { onScreen { $0.draw(bytes) } }
        func size(size: TermSize) { onScreen { $0.sized(size) } }
        // The session's screen shows both of these from what the machine list says.
        func link(link: MachineLink) {}
        func problem(text: String) { onScreen { $0.tell(text) } }
        func ended() {}
    }

    @MainActor
    private final class Delegate: @preconcurrency TerminalViewDelegate {
        private weak var controller: TerminalController?
        init(_ controller: TerminalController) { self.controller = controller }

        func send(source: TerminalView, data: ArraySlice<UInt8>) { controller?.typed(data) }

        func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {}
        func setTerminalTitle(source: TerminalView, title: String) {}
        func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
        func scrolled(source: TerminalView, position: Double) {}
        func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
        func bell(source: TerminalView) {}
        // A program on the machine may not read this phone's clipboard, and copies to it only when
        // the person selects text.
        func clipboardCopy(source: TerminalView, content: Data) {}
        func clipboardRead(source: TerminalView) -> Data? { nil }
        func requestOpenLink(source: TerminalView, link: String, params: [String: String]) {
            guard let url = URL(string: link), url.opensOutside else { return }
            controller?.open(url)
        }
    }
}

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
