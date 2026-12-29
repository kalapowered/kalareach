// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every screen and state, with the fake core, in light and in dark, with a picture of each.

import XCTest

@MainActor
class Screens: XCTestCase {
    var app = XCUIApplication()
    private var look = "light"

    override func setUp() async throws {
        continueAfterFailure = true
    }

    /// Runs one part of the tour twice.
    func bothLooks(_ work: () throws -> Void) rethrows {
        for (appearance, name) in [(XCUIDevice.Appearance.light, "light"), (.dark, "dark")] {
            XCUIDevice.shared.appearance = appearance
            look = name
            try work()
        }
        XCUIDevice.shared.appearance = .light
    }

    func open(_ scenario: String, extra: [String] = []) {
        app.terminate()
        app = XCUIApplication()
        app.launchArguments = ["-fake", scenario] + extra
        app.launch()
    }

    func shot(_ name: String) {
        // Let springs settle before the picture.
        Thread.sleep(forTimeInterval: 0.7)
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = "\(name)-\(look)"
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    @discardableResult
    func tap(_ id: String, file: StaticString = #filePath, line: UInt = #line) -> Bool {
        let element = app.descendants(matching: .any).matching(identifier: id).firstMatch
        guard element.waitForExistence(timeout: 6) else {
            XCTFail("no \(id)", file: file, line: line)
            return false
        }
        element.tap()
        return true
    }

    func button(_ label: String) {
        let button = app.buttons[label].firstMatch
        XCTAssertTrue(button.waitForExistence(timeout: 6), "no button \(label)")
        button.tap()
    }

    func exists(_ id: String, timeout: Double = 6) -> Bool {
        app.descendants(matching: .any).matching(identifier: id).firstMatch.waitForExistence(timeout: timeout)
    }

    /// The sheet that rises by itself, put aside.
    func notNow() {
        if exists("not-now") { tap("not-now") }
    }

    // MARK: The tour

    func testFirstOpenAndPairing() {
        bothLooks {
            open("empty")
            XCTAssertTrue(exists("scan"))
            shot("01-welcome")
            tap("scan")
            shot("02-pair")
            tap("code-field")
            app.typeText("abc")
            tap("digit-2")
            shot("03-code")
            app.typeText("defg")
            shot("04-pairing")
            XCTAssertTrue(exists("allow-notifications", timeout: 10))
            shot("05-notifications")
            tap("not-now")
            XCTAssertTrue(app.staticTexts["Riley's Mac mini"].waitForExistence(timeout: 6))
            shot("06-paired")
        }
    }

    func testNeedsYouAndMachines() {
        bothLooks {
            open("demo")
            XCTAssertTrue(exists("ask-card"))
            shot("10-needs-you")
            tap("more-answers")
            shot("11-needs-you-more")
            app.tap()
            notNow()
            shot("12-machines")
            tap("machine-Studio Mac")
            shot("13-machine")
            app.navigationBars.buttons.firstMatch.tap()
            app.swipeUp()
            shot("14-machines-below")
            tap("machine-MacBook Air")
            shot("15-machine-asleep")
            app.navigationBars.buttons.firstMatch.tap()
            tap("tab-settings")
            shot("16-settings")
            tap("tab-machines")
            tap("new-session")
            XCTAssertTrue(exists("start"))
            shot("17-new-session")
        }
    }

    func testClaudeSession() {
        bothLooks {
            open("demo")
            notNow()
            tap("session-claude")
            XCTAssertTrue(exists("ask-card"))
            shot("20-conversation-waiting")
            app.swipeDown()
            shot("21-conversation-back")
            app.swipeDown()
            app.swipeDown()
            shot("22-conversation-top")
            tap("to-end")
            tap("allow")
            shot("23-allowed")
            XCTAssertTrue(exists("stop"))
            shot("24-working")
            tap("message-field")
            app.typeText("Keep the old totals too")
            shot("25-two-buttons")
            tap("send-queue")
            shot("26-sent")
            tap("all-commands")
            shot("27-palette")
        }
    }

    func testTerminal() {
        bothLooks {
            open("demo")
            notNow()
            tap("session-shell")
            shot("30-shell")
            tap("show-all")
            shot("31-shell-output")
            button("Close")
            tap("pane-terminal")
            XCTAssertTrue(exists("terminal"))
            shot("32-terminal")
            tap("terminal")
            app.typeText("ls\n")
            shot("33-terminal-keyboard")
        }
    }

    func testOtherSessions() {
        bothLooks {
            open("demo")
            notNow()
            tap("session-codex")
            shot("40-codex")
            tap("session-title")
            shot("41-title-menu")
            open("question")
            shot("42-question-sheet")
            notNow()
            tap("session-release")
            shot("43-question")
            open("nano")
            tap("session-nano")
            XCTAssertTrue(exists("screen-text"))
            shot("44-nano")
        }
    }

    func testCards() {
        bothLooks {
            open("demo")
            notNow()
            tap("session-claude")
            app.swipeDown()
            if exists("web-card", timeout: 3) {
                tap("web-card")
                shot("50-web")
                button("Close")
            }
            tap("file-discount-flow.png")
            Thread.sleep(forTimeInterval: 1.5)
            shot("51-quicklook")
        }
    }

    func testStates() {
        bothLooks {
            open("nothing")
            shot("60-nothing-runs")
            open("connecting")
            notNow()
            shot("61-connecting")
            open("removed")
            shot("62-removed-and-old")
            open("many")
            notNow()
            shot("63-many")
            open("long")
            notNow()
            shot("64-long-names")
            tap("session-claude")
            shot("65-long-title")
            open("quiet")
            shot("66-working-row")
            open("faster")
            tap("allow")
            XCTAssertTrue(exists("already-answered"))
            shot("67-somebody-faster")
            open("errors")
            tap("allow")
            XCTAssertTrue(exists("answer-failed"))
            shot("68-answer-failed")
        }
    }

    func testLargeText() {
        let large = ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityL"]
        open("empty", extra: large)
        shot("70-welcome-large")
        open("demo", extra: large)
        shot("71-needs-you-large")
        notNow()
        shot("72-machines-large")
        tap("session-claude")
        shot("73-conversation-large")
    }
}
