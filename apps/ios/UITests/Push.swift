// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The person with the locked phone, for `scripts/push-round.py`: real pushes through Apple from a
// real `kr` with a real Claude Code, answered from the lock screen with the app closed. The script
// gives the runner the code in KR_CODE, the number of rounds in KR_ROUNDS, and in KR_EVENTS the file
// both sides write to and wait on. Without them the test is skipped.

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

    private func answer(_ round: Int, allow: Bool) {
        let asked = notification(containing: "r\(round).txt")
        guard asked.waitForExistence(timeout: 60) else { return note("missed", round) }
        note("shown", round)
        if round <= 2 { shot("round\(round)-asks") }

        // A swipe to the left and "View" open the buttons, as a long press does for a person.
        asked.swipeLeft()
        let view = board.buttons["View"].firstMatch
        if view.waitForExistence(timeout: 3) { view.tap() }
        let button = board.buttons[allow ? "Allow" : "Deny"].firstMatch
        guard button.waitForExistence(timeout: 5) else {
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
        // Out of the way, so that the next round's outcome is its own.
        outcome.swipeLeft()
        let clear = board.buttons["Clear"].firstMatch
        if clear.waitForExistence(timeout: 3) { clear.tap() }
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

    private func shot(_ name: String) {
        try? XCUIScreen.main.screenshot().pngRepresentation
            .write(to: URL(fileURLWithPath: "/tmp/kr-push-\(name).png"))
    }
}
