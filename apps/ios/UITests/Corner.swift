// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// An iPad shows the app in a window as wide as an iPhone, and the window's own buttons stand in the top
// left corner, over whatever the app has there. What the app does about it must change nothing on an iPhone.

import XCTest

extension Screens {
    /// The way to the terminal is free, whatever the name of the session leaves of the row: upright, on
    /// its side and with the largest text.
    func testPadReachesTheTerminal() throws {
        let large = ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"]
        defer { XCUIDevice.shared.orientation = .portrait }
        for (look, extra, session) in [("agent", [], "session-claude"), ("shell", [], "session-shell"), ("largest", large, "session-claude")] {
            XCUIDevice.shared.orientation = .portrait
            // No question rises in this one.
            open("stream", extra: extra)
            _ = try corner()
            XCTAssertTrue(exists(session, timeout: 60))
            // With the largest text in the smaller window of iPadOS 26 the row begins under New session.
            let (row, new) = (app.descendants(matching: .any)[session].firstMatch, app.buttons["new-session"].firstMatch)
            if row.frame.midY > new.frame.minY { app.swipeUp() }
            tap(session)
            for way in [UIDeviceOrientation.portrait, .landscapeLeft] {
                XCUIDevice.shared.orientation = way
                XCTAssertTrue(exists("pane-terminal", timeout: 60))
                shot("96-\(look)-\(way == .portrait ? "upright" : "side")")
                XCTAssertGreaterThanOrEqual(
                    app.scrollViews.firstMatch.frame.minY, app.buttons["pane-terminal"].firstMatch.frame.maxY,
                    "the conversation is over the switch: \(look)")
                XCTAssertFalse(app.buttons["back"].firstMatch.frame.intersects(try corner()), "Back is under the window's buttons: \(look)")
                tap("pane-terminal")
                XCTAssertTrue(exists("terminal", timeout: 60), "the terminal didn't open: \(look)")
                tap("pane-conversation")
            }
        }
    }

    /// A session that is turned on its side and back still answers, in Conversation and in Terminal. Its
    /// header once began a new layout with every layout there, and the app stood still.
    func testSessionTurnsOnItsSideAndBack() {
        defer { XCUIDevice.shared.orientation = .portrait }
        // It stood still in the demo, with the terminal's session turned first and after a moment of rest.
        for (scenario, session) in [("demo", "session-shell"), ("demo", "session-claude"), ("nano", "session-nano")] {
            open(scenario)
            notNow()
            XCTAssertTrue(exists(session, timeout: 60))
            // An iPad shows every row, and its window lies where `pull` doesn't look.
            if app.windows.firstMatch.frame.minX == 0 { pull(session) }
            tap(session)
            for pane in ["pane-conversation", "pane-terminal"] {
                if pane == "pane-terminal" { tap(pane) }
                Thread.sleep(forTimeInterval: 1.4)
                for way in [UIDeviceOrientation.landscapeLeft, .portrait] {
                    XCUIDevice.shared.orientation = way
                    let back = app.buttons["back"].firstMatch
                    guard back.waitForExistence(timeout: 20), back.isHittable else {
                        return XCTFail("the app stands still: \(session), \(pane)")
                    }
                }
            }
        }
    }

    /// The page for the code is closed with a button that is there to see.
    func testPadShowsClose() throws {
        open("empty")
        let corner = try corner()
        XCTAssertTrue(exists("scan", timeout: 60))
        tap("scan")
        XCTAssertTrue(exists("close-pairing", timeout: 60))
        shot("97-pair")
        XCTAssertFalse(app.buttons["close-pairing"].firstMatch.frame.intersects(corner), "Close is under the window's buttons")
        tap("close-pairing")
        XCTAssertTrue(app.buttons["scan"].firstMatch.wait(for: \.isHittable, toEqual: true, timeout: 60), "the page is still there")
    }

    /// Where the window's buttons are. They are the system's, and a test can't ask for them. iPadOS 26 has
    /// them beside the clock, above all that the app shows, and tells the app nothing about them.
    private func corner() throws -> CGRect {
        let window = app.windows.firstMatch.frame
        try XCTSkipIf(window.minX == 0, "only on an iPad")
        let top: CGFloat = if #available(iOS 27, *) { 43 } else { 6 }
        return CGRect(x: window.minX + 20, y: window.minY + top, width: 43, height: 23)
    }
}
