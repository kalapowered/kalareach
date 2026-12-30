// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The key row with real touches. The fake terminal writes "^[" before every cursor key it gets, so
// the pictures show what was sent.

import XCTest

extension Screens {
    func testKeyRow() {
        open("demo")
        notNow()
        tap("session-shell")
        tap("pane-terminal")
        XCTAssertTrue(exists("terminal"))
        let left = app.buttons["Left"].firstMatch
        XCTAssertTrue(left.waitForExistence(timeout: 6))
        let finger = left.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))

        // A swipe that starts on an arrow scrolls the row and sends nothing.
        finger.press(forDuration: 0.02, thenDragTo: finger.withOffset(CGVector(dx: -150, dy: 0)))
        shot("k1-swiped")
        let back = app.coordinate(withNormalizedOffset: .zero)
            .withOffset(CGVector(dx: 30, dy: left.frame.midY))
        back.press(forDuration: 0.02, thenDragTo: back.withOffset(CGVector(dx: 300, dy: 0)))

        left.tap()
        shot("k2-tapped")
        finger.press(forDuration: 0.7)
        shot("k3-held")
        finger.press(forDuration: 0.35, thenDragTo: finger.withOffset(CGVector(dx: 60, dy: 0)))
        shot("k4-dragged")
    }

    /// Dictation puts lines and their ends in at once. They go as a paste, and an armed Ctrl goes
    /// with them: the next letter is just the letter.
    func testSwipeScrollsAnAgentThatDrawsTheWholeScreen() {
        open("full-screen")
        notNow()
        tap("session-claude")
        tap("pane-terminal")
        XCTAssertTrue(exists("terminal"))
        let terminal = app.descendants(matching: .any).matching(identifier: "terminal").firstMatch
        terminal.swipeDown(velocity: .slow)
        terminal.swipeUp(velocity: .slow)
        shot("k6-wheel")
    }

    /// With text selected in a program that takes the mouse, a drag moves the end of the selection and
    /// a tap lets go of it, and the program gets neither. After that the mouse is its own again.
    func testSelectionWhereTheProgramTakesTheMouse() {
        open("full-screen")
        notNow()
        tap("session-claude")
        tap("pane-terminal")
        XCTAssertTrue(exists("terminal"))
        let terminal = app.descendants(matching: .any).matching(identifier: "terminal").firstMatch
        let title = app.descendants(matching: .any).matching(identifier: "session-title").firstMatch
        func at(_ x: Double, _ y: Double) -> XCUICoordinate {
            terminal.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: x, dy: y))
        }
        func menu(_ item: String) {
            let item = app.menuItems[item].firstMatch
            XCTAssertTrue(item.waitForExistence(timeout: 4), "no \(item) in the menu")
            item.tap()
        }

        // The first word, and from its end over the rest of the line.
        at(16, 8).press(forDuration: 1)
        menu("Select")
        shot("k7-word")
        at(37, 9).press(forDuration: 0.1, thenDragTo: at(150, 9), withVelocity: .slow, thenHoldForDuration: 0.3)
        shot("k7-dragged")
        XCTAssertFalse(title.label.contains("got"), "the program got the drag: \(title.label)")
        menu("Copy")
        app.buttons["Paste"].firstMatch.tap()
        Thread.sleep(forTimeInterval: 1)
        XCTAssertTrue(title.label.contains("Draws the whole"), "the drag didn't move the selection: \(title.label)")

        at(16, 8).press(forDuration: 1)
        menu("Select")
        let before = title.label
        at(200, 120).tap()
        shot("k7-let-go")
        XCTAssertEqual(title.label, before, "the program got the tap")
        at(60, 100).press(forDuration: 0.05, thenDragTo: at(240, 100))
        Thread.sleep(forTimeInterval: 1)
        XCTAssertTrue(title.label.contains("got [<0;"), "the program no longer gets the mouse: \(title.label)")
    }

    /// A finger still on an arrow when the computer goes sends nothing more.
    func testHeldArrowStopsWhenTheComputerGoes() {
        open("link-drops")
        notNow()
        tap("session-shell")
        tap("pane-terminal")
        XCTAssertTrue(exists("arrow-down"))
        app.buttons["arrow-down"].press(forDuration: 9)
        let title = app.descendants(matching: .any).matching(identifier: "session-title").firstMatch
        XCTAssertFalse(title.label.contains("typed while away"), "arrows went on after the row turned grey")
    }

    func testDictatedLinesLetGoOfCtrl() {
        open("demo", extra: ["-dictate", "echo one\necho two\n"])
        notNow()
        tap("session-shell")
        tap("pane-terminal")
        let ctrl = app.buttons["Control"].firstMatch
        XCTAssertTrue(ctrl.waitForExistence(timeout: 10))
        ctrl.tap()
        XCTAssertEqual(ctrl.value as? String, "on for one key")
        wait(for: [expectation(for: NSPredicate(format: "value == 'off'"), evaluatedWith: ctrl)], timeout: 30)
    }
}
