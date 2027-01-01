// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the keyboard makes of the letters in the message field.

import XCTest

extension Screens {
    /// An option and a name in quotes reach an agent as they were typed.
    func testDashesAndQuotesStayAsTyped() {
        open("demo")
        notNow()
        tap("session-claude")
        tap("message-field")
        // With the keys: what a test types in one go stays as it is in any case.
        app.keys.matching(identifier: "more").firstMatch.tap()
        for key in ["-", "-", "\""] { app.keys[key].firstMatch.tap() }
        XCTAssertEqual(app.textViews["message-field"].firstMatch.value as? String, "--\"")
        shot("18-dashes")
    }
}
