// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Programs that fill the screen or wait for keys, against a real `kr`. Give the runner the code in
// KR_CODE and, in KR_FOLDER, a folder on the machine with `long.txt`: many lines, some longer than
// a phone is wide. Without them the tests are skipped.

import XCTest

extension Real {
    /// nano from the screen view: the arrows under it, and the cursor kept in view.
    func testNanoArrowsAndCursor() throws {
        let folder = try desk()
        say("nano \(folder)/long.txt")
        XCTAssertTrue(element("screen-text").waitForExistence(timeout: 20), "no screen of nano")
        shot("s01-nano")
        // Ten lines down, as fast as the taps come.
        for _ in 0..<10 { app.buttons["arrow-down"].tap() }
        shot("s02-ten-down")
        app.buttons["arrow-down"].press(forDuration: 2.5)
        shot("s03-held-down")
        app.buttons["arrow-right"].press(forDuration: 3)
        shot("s04-held-right")
        // The keyboard takes half the room, and the cursor's line stays in sight.
        tap("message-field")
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 6))
        shot("s05-keyboard")
        app.typeText("MARK")
        tap("send")
        shot("s06-typed")
        app.buttons["arrow-left"].press(forDuration: 3)
        shot("s07-back-left")
        app.buttons["arrow-up"].press(forDuration: 2.5)
        shot("s08-back-up")
    }

    /// Pairs, opens a shell on the machine and gives the folder that the test works in.
    private func desk() throws -> String {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let folder = environment["KR_FOLDER"] else {
            throw XCTSkip("no desk to try against")
        }
        continueAfterFailure = false
        app.launch()
        pair(code)
        tap("new-session-here")
        tap("app-terminal")
        tap("start")
        XCTAssertTrue(element("message-field").waitForExistence(timeout: 30), "no session came up")
        return folder
    }
}
