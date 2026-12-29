// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The app with the real core against a real `kr`, from pairing to closing what it started. Run
// `kr pair` on the machine and give the runner the code in KR_CODE and the machine's name in
// KR_MACHINE. Without them the test is skipped.

import XCTest

@MainActor
final class Real: XCTestCase {
    private let app = XCUIApplication()

    func testPairStartTypeAndClose() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let machine = environment["KR_MACHINE"] else {
            throw XCTSkip("no machine to try against")
        }
        continueAfterFailure = false
        app.launch()

        tap("type-code")
        tap("code-field")
        app.typeText(code)
        XCTAssertTrue(element("allow-notifications").waitForExistence(timeout: 60), "pairing did not finish")
        tap("not-now")
        XCTAssertTrue(element("machine-\(machine)").waitForExistence(timeout: 20))
        shot("80-real-paired")

        tap("new-session")
        tap("app-terminal")
        tap("start")
        XCTAssertTrue(element("message-field").waitForExistence(timeout: 30), "no session came up")
        shot("81-real-started")

        // Type on the terminal, and see on the machine that it arrived.
        tap("pane-terminal")
        XCTAssertTrue(element("terminal").waitForExistence(timeout: 10))
        tap("terminal")
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 6))
        for letter in "touch" { app.keys[String(letter)].tap() }
        app.keys["space"].tap()
        for letter in "typed" { app.keys[String(letter)].tap() }
        app.keyboards.buttons.matching(NSPredicate(format: "identifier ==[c] 'return'")).firstMatch.tap()
        Thread.sleep(forTimeInterval: 2)
        shot("82-real-terminal")

        tap("pane-conversation")
        tap("message-field")
        app.typeText("echo hello from the phone")
        tap("send")
        Thread.sleep(forTimeInterval: 5)
        shot("83-real-conversation")

        app.buttons["Back"].firstMatch.tap()
        let row = app.buttons.matching(NSPredicate(format: "identifier BEGINSWITH 'session-'")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 10), "the session is not in the list")
        shot("84-real-list")
        row.press(forDuration: 1.2)
        app.buttons["End session"].firstMatch.tap()
        // It asks only when something runs.
        let again = app.sheets.buttons["End session"].firstMatch
        if again.waitForExistence(timeout: 2) { again.tap() }
        XCTAssertTrue(row.waitForNonExistence(timeout: 15), "the session did not end")
        shot("85-real-closed")
    }

    override func tearDown() async throws {
        if (testRun?.failureCount ?? 0) > 0 { shot("89-real-failed") }
    }

    private func element(_ id: String) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: id).firstMatch
    }

    private func tap(_ id: String, file: StaticString = #filePath, line: UInt = #line) {
        let element = element(id)
        XCTAssertTrue(element.waitForExistence(timeout: 20), "no \(id)", file: file, line: line)
        element.tap()
    }

    private func shot(_ name: String) {
        Thread.sleep(forTimeInterval: 1)
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = "\(name)-light"
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
