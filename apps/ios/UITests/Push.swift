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

    /// One answer from the lock screen with the app closed.
    private func act(_ kind: String, _ round: Int, asked text: String, button name: String, outcome: String,
                     typing: String? = nil) {
        app.terminate()
        lock()
        note("ready-\(kind)", round)
        let asked = notification(containing: text)
        guard asked.waitForExistence(timeout: 90) else { return note("missed-\(kind)", round) }
        shot("\(kind)\(round)-asks")
        guard let button = expand(asked, for: name) else {
            shot("\(kind)\(round)-no-buttons")
            return note("no-buttons-\(kind)", round)
        }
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
        notification.swipeLeft()
        let view = board.buttons["View"].firstMatch
        if view.waitForExistence(timeout: 3) { view.tap() }
        let button = board.buttons[name].firstMatch
        return button.waitForExistence(timeout: 5) ? button : nil
    }

    /// Out of the way, so that the next round's outcome is its own.
    private func clear(_ notification: XCUIElement) {
        // It can go before this reaches it, and a swipe at nothing fails the whole test.
        guard notification.exists else { return }
        notification.swipeLeft()
        let clear = board.buttons["Clear"].firstMatch
        if clear.waitForExistence(timeout: 3) { clear.tap() }
    }

    private func answer(_ round: Int, allow: Bool) {
        let asked = notification(containing: "r\(round).txt")
        guard asked.waitForExistence(timeout: 60) else { return note("missed", round) }
        note("shown", round)
        if round <= 2 { shot("round\(round)-asks") }

        guard let button = expand(asked, for: allow ? "Allow" : "Deny") else {
            shot("round\(round)-no-buttons")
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
        // A simulator that allowed notifications before is not asked again.
        let offer = element("allow-notifications")
        let end = Date().addingTimeInterval(60)
        while !offer.exists && !element("new-session").exists && Date() < end {
            Thread.sleep(forTimeInterval: 1)
        }
        if offer.waitForExistence(timeout: 3) {
            offer.tap()
            let allow = board.alerts.buttons["Allow"]
            if allow.waitForExistence(timeout: 5) { allow.tap() }
        } else {
            XCTAssertTrue(element("new-session").exists, "pairing did not finish")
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
