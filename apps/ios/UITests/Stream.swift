// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A reply that grows from its first words. Record the screen meanwhile and look at the frames: the
// text grows where it is, without a jump.

import XCTest

@MainActor
final class StreamedReply: XCTestCase {
    func testFirstReply() { reply("stream") }

    /// Below more than a screen of conversation.
    func testFirstReplyFurtherDown() { reply("stream-long") }

    /// The end reached by hand counts as the end. In the pause, where nothing moves: during the
    /// stream a test's slow gestures never catch up with it.
    func testEndReachedByHandIsFollowed() {
        let app = reply("stream-pause", settle: 0)
        let text = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "The totals are kept")).firstMatch
        XCTAssertTrue(text.waitForExistence(timeout: 10), "no reply")
        let said = text.label.count
        let middle = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.35))
        func drag(_ points: CGFloat) {
            middle.press(forDuration: 0.05, thenDragTo: middle.withOffset(CGVector(dx: 0, dy: points)),
                         withVelocity: 300, thenHoldForDuration: 0.2)
        }
        drag(100)
        drag(-200)
        let there = settled(text)
        XCTAssertEqual(text.label.count, said, "the pause ended before the drags")
        XCTAssertTrue(arrives(text, 500), "the reply stopped")
        XCTAssertLessThan(text.frame.minY, there - 50, "the end is not followed after a scroll back")
        XCTAssertFalse(app.descendants(matching: .any).matching(identifier: "to-end").firstMatch.exists)
    }

    /// A scroll up, however small, ends the following; the button starts it again.
    func testScrollUpIsKept() {
        let app = reply("stream-pause", settle: 0)
        // The reply: its top says where the page is, and its length how much has arrived.
        let text = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "The totals are kept")).firstMatch
        XCTAssertTrue(text.waitForExistence(timeout: 10), "no reply")
        let end = app.descendants(matching: .any).matching(identifier: "to-end").firstMatch
        let middle = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.35))
        func drag(_ points: CGFloat) {
            middle.press(forDuration: 0.05, thenDragTo: middle.withOffset(CGVector(dx: 0, dy: points)),
                         withVelocity: 30, thenHoldForDuration: 0.2)
        }

        // While nothing arrives: a scroll up of a few points, then more words.
        let said = text.label.count
        let before = settled(text)
        drag(15)
        let small = settled(text)
        XCTAssertEqual(text.label.count, said, "the pause ended too soon for the small drag")
        XCTAssertGreaterThan(small - before, 1, "the small drag moved nothing")
        XCTAssertLessThan(small - before, 8, "the small drag was not small")
        XCTAssertTrue(arrives(text, 500), "the reply stopped")
        XCTAssertEqual(text.frame.minY, small, accuracy: 1, "a small scroll up was undone")
        XCTAssertTrue(end.exists, "no way back to the end")

        // The button starts the following again. The measure must see that, or it proves nothing.
        end.tap()
        XCTAssertTrue(end.waitForNonExistence(timeout: 5), "not at the end")
        let followed = text.frame.minY
        XCTAssertTrue(arrives(text, 500), "the reply stopped")
        XCTAssertLessThan(text.frame.minY, followed - 50, "the end is not followed")
        XCTAssertFalse(end.exists, "the button came back while the end was followed")

        // And while the words arrive.
        drag(60)
        let kept = settled(text)
        XCTAssertTrue(arrives(text, 500), "the reply stopped")
        XCTAssertEqual(text.frame.minY, kept, accuracy: 1, "the words that arrived moved the page")
        XCTAssertTrue(end.exists, "no way back to the end")
    }

    /// Waits for words, not for time.
    private func arrives(_ text: XCUIElement, _ more: Int) -> Bool {
        let from = text.label.count
        let deadline = Date().addingTimeInterval(30)
        while Date() < deadline {
            if text.label.count >= from + more { return true }
            Thread.sleep(forTimeInterval: 0.1)
        }
        return false
    }

    /// The top of the reply once it stands still.
    private func settled(_ text: XCUIElement) -> CGFloat {
        var last = text.frame.minY
        for _ in 0..<20 {
            Thread.sleep(forTimeInterval: 0.2)
            let now = text.frame.minY
            if abs(now - last) < 0.1 { return now }
            last = now
        }
        return last
    }

    @discardableResult
    private func reply(_ scenario: String, settle: TimeInterval = 8) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["-fake", scenario]
        app.launch()
        let any = app.descendants(matching: .any)
        let later = any.matching(identifier: "not-now").firstMatch
        if later.waitForExistence(timeout: 3) {
            // The sheet takes no taps for a moment after it appears.
            Thread.sleep(forTimeInterval: 1.4)
            later.tap()
        }
        any.matching(identifier: "session-claude").firstMatch.tap()
        any.matching(identifier: "message-field").firstMatch.tap()
        app.typeText("Keep the totals in one place")
        any.matching(identifier: "send").firstMatch.tap()
        Thread.sleep(forTimeInterval: settle)
        return app
    }
}
