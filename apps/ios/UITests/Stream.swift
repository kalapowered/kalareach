// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A reply that grows from its first words. Record the screen meanwhile and look at the frames: the
// text grows where it is, without a jump.

import XCTest

@MainActor
final class StreamedReply: XCTestCase {
    func testFirstReply() { reply("stream") }

    /// Below more than a screen of conversation.
    func testFirstReplyFurtherDown() { reply("stream-long") }

    /// A scroll up, however small, ends the following; the end starts it again.
    func testScrollUpIsKept() {
        let app = reply("stream-long", settle: 2)
        let mine = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label == %@", "You said: Keep the totals in one place")).firstMatch
        XCTAssertTrue(mine.waitForExistence(timeout: 3), "no message")
        let middle = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.35))
        middle.press(forDuration: 0.05, thenDragTo: middle.withOffset(CGVector(dx: 0, dy: 60)),
                     withVelocity: .slow, thenHoldForDuration: 0.3)
        Thread.sleep(forTimeInterval: 0.5)
        let left = mine.frame.minY
        Thread.sleep(forTimeInterval: 3)
        XCTAssertEqual(mine.frame.minY, left, accuracy: 2, "the words that arrived moved the page")

        let end = app.descendants(matching: .any).matching(identifier: "to-end").firstMatch
        XCTAssertTrue(end.waitForExistence(timeout: 3), "no way back to the end")
        end.tap()
        XCTAssertTrue(end.waitForNonExistence(timeout: 5), "not at the end")
    }

    @discardableResult
    private func reply(_ scenario: String, settle: TimeInterval = 8) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["-fake", scenario]
        app.launch()
        let any = app.descendants(matching: .any)
        let later = any.matching(identifier: "not-now").firstMatch
        if later.waitForExistence(timeout: 3) { later.tap() }
        any.matching(identifier: "session-claude").firstMatch.tap()
        any.matching(identifier: "message-field").firstMatch.tap()
        app.typeText("Keep the totals in one place")
        any.matching(identifier: "send").firstMatch.tap()
        Thread.sleep(forTimeInterval: settle)
        return app
    }
}
