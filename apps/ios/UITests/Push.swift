// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The person with the locked phone, for `scripts/push-round.py`: real pushes through Apple from a
// real `kr` with a real Claude Code, answered from the lock screen with the app closed. The script
// gives the runner the code in KR_CODE, in KR_EVENTS the file both sides write to and wait on, and
// the number of rounds in KR_ROUNDS or of times in KR_TIMES. Without them a test is skipped.

import XCTest

@MainActor
final class PushRound: XCTestCase {
    private let app = XCUIApplication()
    private let board = XCUIApplication(bundleIdentifier: "com.apple.springboard")
    private var events = ""

    func testAnswerFromTheLockScreen() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let file = environment["KR_EVENTS"],
              let rounds = environment["KR_ROUNDS"].flatMap(Int.init)
        else { throw XCTSkip("no desk to try against") }
        events = file
        app.launch()
        pair(code)

        for round in 1...rounds {
            app.terminate()
            lock()
            note("ready", round)
            answer(round, allow: round % 2 == 1)
        }
    }

    /// A choice from several, a typed reply, and "Remove phone" for a phone that was just paired.
    func testChooseTypeAndRemove() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let file = environment["KR_EVENTS"],
              let times = environment["KR_TIMES"].flatMap(Int.init)
        else { throw XCTSkip("no desk to try against") }
        events = file
        app.launch()
        pair(code)

        for round in 1...times {
            act("choose", round, asked: "number \(round)", button: "Green", outcome: "Green")
        }
        for round in 1...times {
            act("type", round, asked: "fruit \(round)", button: "Reply", outcome: "Mango \(round)",
                typing: "Mango \(round)")
        }
        for round in 1...times { remove(round) }
    }

    /// "When work finishes", on and then off: a long turn is announced on the locked phone only
    /// while it is on, and what asks comes either way. The script gives the word that each turn
    /// ends with.
    func testFinishedSwitch() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let file = environment["KR_EVENTS"],
              let words = environment["KR_FINISHED"]?.split(separator: " ").map(String.init)
        else { throw XCTSkip("no desk to try against") }
        events = file
        app.launch()
        pair(code)

        for (word, state) in zip(words, ["on", "off"]) {
            if state == "off" {
                app.activate()
                app.buttons["Settings"].firstMatch.tap()
                let toggle = app.switches["notify-finished"]
                XCTAssertTrue(toggle.waitForExistence(timeout: 10), "no switch")
                toggle.switches.firstMatch.tap()
                XCTAssertEqual(toggle.value as? String, "0")
                shot("finished-switch-off")
                note("switched", 0)
                until("told")
            }
            app.terminate()
            lock()
            note("ready-\(state)", 0)
            let asked = notification(containing: "sleep 40")
            guard asked.waitForExistence(timeout: 90) else { return note("unasked-\(state)", 0) }
            note("asked-\(state)", 0)
            until("ended-\(state)")
            let said = notification(containing: word).waitForExistence(timeout: 5)
            shot("finished-\(state)")
            note(said ? "announced-\(state)" : "silent-\(state)", 0)
        }
    }

    /// Waits for the script to have written `name`.
    private func until(_ name: String) {
        let end = Date().addingTimeInterval(240)
        while !((try? String(contentsOfFile: events, encoding: .utf8)) ?? "").contains("\(name) "), Date() < end {
            Thread.sleep(forTimeInterval: 1)
        }
    }

    /// One answer from the lock screen with the app closed.
    private func act(_ kind: String, _ round: Int, asked text: String, button name: String, outcome: String,
                     typing: String? = nil) {
        app.terminate()
        lock()
        // An earlier round's answer must not pass for this round's.
        clear(notification(containing: outcome))
        note("ready-\(kind)", round)
        let asked = notification(containing: text)
        guard asked.waitForExistence(timeout: 90) else { return note("missed-\(kind)", round) }
        // A busy computer hears of an ask from the agent seconds after its screen showed it, and the
        // screen's notification, without buttons, then gives way to the ask's own.
        Thread.sleep(forTimeInterval: 10)
        shot("\(kind)\(round)-asks")
        guard let button = buttons(of: text, for: name) else {
            shot("\(kind)\(round)-no-buttons")
            XCUIDevice.shared.press(.home)
            return note("no-buttons-\(kind)", round)
        }
        // For the picture: the card is still growing when its buttons can already be found.
        Thread.sleep(forTimeInterval: 2)
        shot("\(kind)\(round)-buttons")
        button.tap()
        if let typing {
            let field = board.textViews.firstMatch
            _ = field.waitForExistence(timeout: 5)
            (field.exists ? field : board.textFields.firstMatch).typeText(typing)
            shot("\(kind)\(round)-typing")
            board.buttons["Send"].firstMatch.tap()
        }
        let said = notification(containing: outcome)
        guard said.waitForExistence(timeout: 30) else {
            shot("\(kind)\(round)-no-outcome")
            return note("no-outcome-\(kind)", round)
        }
        shot("\(kind)\(round)-outcome")
        note("outcome-\(kind)", round)
        clear(said)
    }

    /// A new phone is paired while this one is locked. "Remove phone" opens the app and removes it.
    private func remove(_ round: Int) {
        app.terminate()
        lock()
        note("ready-remove", round)
        let paired = notification(containing: "was just paired")
        guard paired.waitForExistence(timeout: 90) else { return note("missed-remove", round) }
        shot("remove\(round)-asks")
        guard let button = expand(paired, for: "Remove phone") else {
            shot("remove\(round)-no-buttons")
            return note("no-buttons-remove", round)
        }
        shot("remove\(round)-buttons")
        button.tap()
        guard app.wait(for: .runningForeground, timeout: 20) else { return note("no-outcome-remove", round) }
        let removed = board.staticTexts.containing(NSPredicate(format: "label BEGINSWITH 'Removed'")).firstMatch
        let said = removed.waitForExistence(timeout: 20)
        shot("remove\(round)-outcome")
        note(said ? "outcome-remove" : "no-outcome-remove", round)
        Thread.sleep(forTimeInterval: 3)
    }

    /// A swipe to the left and "View" open the buttons, as a long press does for a person.
    private func expand(_ notification: XCUIElement, for name: String) -> XCUIElement? {
        // A locked phone can say only how many there are, until that line is tapped.
        let count = board.descendants(matching: .any)
            .matching(NSPredicate(format: "label MATCHES '[0-9]+ Notifications?'")).firstMatch
        if !notification.isHittable, count.exists {
            count.tap()
            Thread.sleep(forTimeInterval: 1)
        }
        guard swipeLeft(notification) else { return nil }
        let view = board.buttons["View"].firstMatch
        if view.waitForExistence(timeout: 3) { view.tap() }
        let button = board.buttons[name].firstMatch
        if button.waitForExistence(timeout: 5) { return button }
        // The card of a long note offers Allow only once its end has been on the screen.
        for _ in 1...20 where board.buttons["Deny"].exists {
            board.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.45))
                .press(forDuration: 0.05,
                       thenDragTo: board.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.2)))
            if button.waitForExistence(timeout: 1) { return button }
        }
        return nil
    }

    /// The buttons of the notification with these words, also when another one takes its place.
    private func buttons(of text: String, for name: String) -> XCUIElement? {
        for _ in 1...4 {
            let asked = notification(containing: text)
            guard asked.waitForExistence(timeout: 30) else { return nil }
            if let button = expand(asked, for: name) { return button }
            // Closes what opened without them.
            board.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.02)).tap()
            Thread.sleep(forTimeInterval: 5)
        }
        return nil
    }

    /// A notification can go at any moment, and a swipe at one that went ends the whole test: this
    /// swipes where it was last seen.
    private func swipeLeft(_ notification: XCUIElement) -> Bool {
        guard let frame = try? notification.snapshot().frame else { return false }
        let screen = board.coordinate(withNormalizedOffset: .zero)
        screen.withOffset(CGVector(dx: frame.maxX - 30, dy: frame.midY))
            .press(forDuration: 0.05,
                   thenDragTo: screen.withOffset(CGVector(dx: frame.minX + 60, dy: frame.midY)))
        return true
    }

    /// Out of the way, so that the next round's outcome is its own.
    private func clear(_ notification: XCUIElement) {
        guard swipeLeft(notification) else { return }
        // A stack of them says "Clear All".
        let clear = board.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Clear'")).firstMatch
        if clear.waitForExistence(timeout: 3) { clear.tap() }
    }

    private func answer(_ round: Int, allow: Bool) {
        let asked = notification(containing: "r\(round).txt")
        guard asked.waitForExistence(timeout: 60) else { return note("missed", round) }
        note("shown", round)
        if round <= 2 { shot("round\(round)-asks") }

        guard let button = buttons(of: "r\(round).txt", for: allow ? "Allow" : "Deny") else {
            shot("round\(round)-no-buttons")
            // The opened notification would stay over the next round's.
            XCUIDevice.shared.press(.home)
            return note("no-buttons", round)
        }
        if round <= 2 { shot("round\(round)-buttons") }
        note("tapped", round)
        button.tap()

        let outcome = notification(containing: allow ? "Allowed" : "Denied")
        guard outcome.waitForExistence(timeout: 30) else {
            shot("round\(round)-no-outcome")
            return note("no-outcome", round)
        }
        note("outcome", round)
        if round <= 2 { shot("round\(round)-outcome") }
        clear(outcome)
    }

    private func pair(_ code: String) {
        for id in ["type-code", "code-field"] {
            let element = element(id)
            XCTAssertTrue(element.waitForExistence(timeout: 20), "no \(id)")
            element.tap()
        }
        app.typeText(code)
        // A simulator that allowed notifications before is not asked again. The computer's page is there
        // before the pairing screen has gone from in front of it.
        let offer = element("allow-notifications")
        let page = element("new-session")
        let end = Date().addingTimeInterval(60)
        while !offer.exists && !(page.exists && page.isHittable) && Date() < end {
            Thread.sleep(forTimeInterval: 1)
        }
        if offer.waitForExistence(timeout: 3) {
            offer.tap()
            let allow = board.alerts.buttons["Allow"]
            // A sheet that still moves can miss a tap.
            if !allow.waitForExistence(timeout: 8), offer.exists { offer.tap() }
            if allow.waitForExistence(timeout: 8) { allow.tap() }
        } else {
            XCTAssertTrue(page.exists && page.isHittable, "pairing did not finish")
        }
        // The app has to stay open until Apple's token has reached our server and the pass the
        // machine. The script sees that and says so.
        let passed = Date().addingTimeInterval(120)
        while !((try? String(contentsOfFile: events, encoding: .utf8)) ?? "").contains("passed") && Date() < passed {
            Thread.sleep(forTimeInterval: 1)
        }
    }

    /// The side button. No press of the Home button afterwards: with no passcode that unlocks.
    private func lock() {
        XCUIDevice.shared.perform(NSSelectorFromString("pressLockButton"))
        Thread.sleep(forTimeInterval: 1)
    }

    private func notification(containing text: String) -> XCUIElement {
        board.descendants(matching: .any).matching(identifier: "NotificationShortLookView")
            .matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
    }

    private func element(_ id: String) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: id).firstMatch
    }

    private func note(_ name: String, _ round: Int) {
        let line = "\(name) \(round) \(Date().timeIntervalSince1970)\n"
        let handle = FileHandle(forWritingAtPath: events)
        XCTAssertNotNil(handle, "no events file")
        _ = try? handle?.seekToEnd()
        try? handle?.write(contentsOf: Data(line.utf8))
        try? handle?.close()
    }

    /// The script takes the picture from outside. XCTest's own shows a locked phone some minutes
    /// ahead, with the clock forward and "now" turned into "5m ago".
    private func shot(_ name: String) {
        let file = "/tmp/kr-push-\(name).png"
        try? FileManager.default.removeItem(atPath: file)
        note("picture-\(name)", 0)
        let until = Date().addingTimeInterval(15)
        while !FileManager.default.fileExists(atPath: file), Date() < until {
            Thread.sleep(forTimeInterval: 0.2)
        }
    }
}
