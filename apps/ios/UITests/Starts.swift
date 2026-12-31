// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The app starts and stays up: as it is installed, and after a computer whose web app was opened is
// gone, which makes it tidy up at its next start.

import XCTest

@MainActor
final class Starts: XCTestCase {
    private var app = XCUIApplication()

    func testStartsFiveTimes() {
        for start in 1...5 {
            app.terminate()
            app.launch()
            staysUp("start \(start)")
        }
    }

    func testStartsAfterAComputerIsGone() {
        app.launchArguments = ["-fake", "demo"]
        app.launch()
        tap("not-now")
        tap("session-claude")
        app.swipeDown()
        tap("web-card")
        Thread.sleep(forTimeInterval: 4)
        app.terminate()
        // The same phone, and the computer is not on it any more.
        app.launchArguments = ["-fake", "empty"]
        app.launch()
        staysUp("the start that removes its web data")
    }

    /// Waits for the app to go, which also keeps what the test knows about it up to date: its state
    /// stays as it was while the test sleeps.
    private func staysUp(_ when: String) {
        XCTAssertFalse(app.wait(for: .notRunning, timeout: 10), "gone after \(when)")
    }

    private func tap(_ id: String) {
        let element = app.descendants(matching: .any).matching(identifier: id).firstMatch
        XCTAssertTrue(element.waitForExistence(timeout: 20), "no \(id)")
        // The sheet takes no taps for a moment after it appears.
        if id == "not-now" { Thread.sleep(forTimeInterval: 1.4) }
        element.tap()
    }
}
