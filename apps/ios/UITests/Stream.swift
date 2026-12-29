// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A reply that grows from its first words. Record the screen meanwhile and look at the frames: the
// text grows where it is, without a jump.

import XCTest

@MainActor
final class StreamedReply: XCTestCase {
    func testFirstReply() { reply("stream") }

    /// Below more than a screen of conversation.
    func testFirstReplyFurtherDown() { reply("stream-long") }

    private func reply(_ scenario: String) {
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
        Thread.sleep(forTimeInterval: 8)
    }
}
