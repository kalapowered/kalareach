// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The app with the real core against a real `kr`, from pairing to closing what it started. Run
// `kr pair` on the machine and give the runner the code in KR_CODE and the machine's name in
// KR_MACHINE. Without them the test is skipped.

import XCTest

@MainActor
final class Real: XCTestCase {
    let app = XCUIApplication()
    private let look = ProcessInfo.processInfo.environment["KR_LOOK"] ?? "light"

    func testPairStartTypeAndClose() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let machine = environment["KR_MACHINE"] else {
            throw XCTSkip("no machine to try against")
        }
        continueAfterFailure = false
        app.launch()
        pair(code)
        XCTAssertTrue(element("machine-\(machine)").waitForExistence(timeout: 20))
        shot("80-real-paired")

        // Pairing ends on the new computer's page.
        tap("new-session-here")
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

    /// Claude Code on a real machine: started from the phone, talked to, one permission allowed on
    /// the phone and one at the desk. `scripts/desk.py` plays the machine and the person at it: give
    /// the runner its code in KR_CODE and its folder in KR_FOLDER.
    func testClaudeStartTalkAndAllow() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let folder = environment["KR_FOLDER"] else {
            throw XCTSkip("no desk to try against")
        }
        guard environment["KR_NO_AGENTS"] == nil else { throw XCTSkip("no Claude Code on this computer") }
        continueAfterFailure = false
        app.launch()
        pair(code)
        // Pairing ends on the new computer's page.
        tap("new-session-here")
        tap("another-folder")
        tap("folder-field")
        app.typeText(folder + "\n")
        tap("app-claude")
        shot("90-claude-new-session")
        tap("start")
        XCTAssertTrue(element("message-field").waitForExistence(timeout: 30), "no session came up")

        // A new folder: Claude Code asks whether it can be trusted, and the phone shows that as a card.
        let trust = element("ask-card")
        if trust.waitForExistence(timeout: 30) {
            shot("91-claude-trust")
            app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Yes'")).firstMatch.tap()
            tap("send-answer")
            XCTAssertTrue(trust.waitForNonExistence(timeout: 30), "the question stayed")
        }
        let starting = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS 'Starting Claude Code'")).firstMatch
        XCTAssertTrue(starting.waitForNonExistence(timeout: 60), "Claude Code did not become ready")
        Thread.sleep(forTimeInterval: 2)
        shot("93-claude-ready")

        say("Reply with exactly the word PONG and nothing else.")
        XCTAssertTrue(text(beginning: "PONG").waitForExistence(timeout: 90), "no reply")
        shot("94-claude-replied")

        say("Run exactly this with Bash: touch phone.txt")
        XCTAssertTrue(element("ask-card").waitForExistence(timeout: 90), "no question")
        shot("95-claude-asks")
        tap("allow")
        XCTAssertTrue(element("ask-card").waitForNonExistence(timeout: 30), "the card stayed")
        Thread.sleep(forTimeInterval: 6)
        shot("96-claude-allowed")

        say("Run exactly this with Bash: touch desk.txt")
        XCTAssertTrue(element("ask-card").waitForExistence(timeout: 90), "no second question")
        shot("97-claude-asks-again")
        XCTAssertTrue(element("ask-card").waitForNonExistence(timeout: 60), "the desk's answer did not arrive")
        Thread.sleep(forTimeInterval: 6)
        shot("98-claude-answered-at-desk")
    }

    /// A picture on a real machine, opened on the phone. `scripts/desk.py` puts it there, with a
    /// command that points at it: give the runner its code in KR_CODE and its folder in KR_FOLDER.
    func testOpenAPictureFromTheMachine() throws {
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
        say("sh \(folder)/show")
        let picture = element("file-flow.png")
        XCTAssertTrue(picture.waitForExistence(timeout: 30), "no line for the picture")
        Thread.sleep(forTimeInterval: 5)
        shot("86-real-picture")
        picture.tap()
        Thread.sleep(forTimeInterval: 12)
        shot("87-real-picture-open")
    }

    /// Lines that scrolled away keep their colours when the size changes, and the signs that agents
    /// draw are there. `sh folder/signs` writes both.
    func testTerminalScrolledBack() throws {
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
        say("sh \(folder)/signs")
        Thread.sleep(forTimeInterval: 3)
        tap("pane-terminal")
        XCTAssertTrue(element("terminal").waitForExistence(timeout: 10))
        Thread.sleep(forTimeInterval: 2)
        shot("88-real-signs-now")
        back(to: "88b-real-signs-back")
        // The keyboard takes half the room away, and the session takes the phone's size.
        tap("terminal")
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 6))
        Thread.sleep(forTimeInterval: 3)
        back(to: "89-real-signs-resized")
    }

    /// Scrolls the Terminal to its oldest lines.
    private func back(to name: String) {
        for _ in 0..<6 { element("terminal").swipeDown(velocity: .fast) }
        Thread.sleep(forTimeInterval: 2)
        shot(name)
    }

    func pair(_ code: String) {
        tap("type-code")
        tap("code-field")
        app.typeText(code)
        XCTAssertTrue(element("allow-notifications").waitForExistence(timeout: 60), "pairing did not finish")
        tap("not-now")
    }

    func say(_ words: String) {
        tap("message-field")
        app.typeText(words)
        tap("send")
    }

    func text(beginning: String) -> XCUIElement {
        app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", beginning)).firstMatch
    }

    override func tearDown() async throws {
        if (testRun?.failureCount ?? 0) > 0 { shot("89-real-failed") }
    }

    func element(_ id: String) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: id).firstMatch
    }

    func tap(_ id: String, file: StaticString = #filePath, line: UInt = #line) {
        let element = element(id)
        XCTAssertTrue(element.waitForExistence(timeout: 20), "no \(id)", file: file, line: line)
        // A card takes no touches until it has stood still.
        if ["allow", "send-answer", "not-now"].contains(id) { Thread.sleep(forTimeInterval: 1.4) }
        element.tap()
    }

    func shot(_ name: String) {
        Thread.sleep(forTimeInterval: 1)
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = "\(name)-\(look)"
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
