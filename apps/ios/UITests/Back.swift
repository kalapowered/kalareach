// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Somebody comes back to a conversation that went on for half an hour: when what they read was said,
// where they stopped, and one tap to it.

import XCTest

private extension Screens {
    var line: XCUIElement { app.staticTexts["new-since"].firstMatch }
    var up: XCUIElement { app.buttons["to-line"].firstMatch }
    var down: XCUIElement { app.buttons["to-end"].firstMatch }
    func row(_ words: String) -> XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", words)).firstMatch
    }
    var top: CGFloat { app.descendants(matching: .any).matching(identifier: "session-title").firstMatch.frame.maxY }

    /// What the time lines say, from above.
    var times: [String] { app.staticTexts.matching(identifier: "time").allElementsBoundByIndex.map(\.label) }

    /// Once the page is opened, it stands at its end.
    func opened(_ scenario: String, extra: [String] = []) {
        open(scenario, extra: extra)
        tap("session-claude")
        XCTAssertTrue(exists("message-field"))
        // Read, and not only opened.
        Thread.sleep(forTimeInterval: 1.5)
    }

    /// One tap to where the person stopped, and one to the end.
    func thereAndBack(_ name: String) {
        XCTAssertTrue(up.waitForExistence(timeout: 5), "no way to where the person stopped")
        XCTAssertEqual(up.label, "Go to where you stopped")
        let last = row("reports are in")
        XCTAssertTrue(last.isHittable, "not opened at the end")
        shot("\(name)-1-opened")
        up.tap()
        XCTAssertTrue(line.waitForExistence(timeout: 5), "no line")
        XCTAssertTrue(down.waitForExistence(timeout: 2), "no way to the end")
        let there = line.frame.minY
        XCTAssertLessThan(there - top, 60, "the line is not at the top")
        XCTAssertGreaterThan(there, top - 20, "the line is above the top")
        XCTAssertTrue(line.label.hasPrefix("New since "), line.label)
        let below = row("api has finished").frame.minY - line.frame.maxY
        XCTAssertTrue((0..<30).contains(below), "not above the first new row: \(below)")
        XCTAssertFalse(up.exists, "still a way up")
        shot("\(name)-2-where-i-stopped")
        // The rows before it come in above it.
        XCTAssertTrue(app.staticTexts["Earlier messages"].firstMatch.waitForNonExistence(timeout: 8), "none came")
        Thread.sleep(forTimeInterval: 0.5)
        XCTAssertEqual(line.frame.minY, there, accuracy: 1, "the page moved")
        down.tap()
        XCTAssertTrue(down.waitForNonExistence(timeout: 5), "not at the end")
        XCTAssertFalse(up.exists, "the way up is back")
        Thread.sleep(forTimeInterval: 0.5)
        XCTAssertLessThan(last.frame.maxY, app.frame.maxY, "the end isn't there")
        shot("\(name)-3-at-the-end")
    }

}

extension Screens {
    /// The page was closed.
    func testSixtyNewRows() {
        opened("back-60")
        XCTAssertFalse(up.exists)
        XCTAssertFalse(line.exists)
        shot("60-0-before")
        // One line for each part of the day, and none runs ahead of the next.
        let clock = DateFormatter()
        (clock.dateStyle, clock.timeStyle) = (.none, .short)
        let times = times
        XCTAssertEqual(times.count, 7, "\(times)")
        XCTAssertGreaterThanOrEqual(times.count { $0.hasPrefix("Yesterday ") }, 2, "\(times)")
        let today = times.compactMap { clock.date(from: $0) }
        XCTAssertEqual(today, today.sorted(), "\(times)")
        tap("back")
        tap("session-claude")
        // Left while they read there, they find the place again.
        XCTAssertTrue(up.waitForExistence(timeout: 5), "no way to where the person stopped")
        Thread.sleep(forTimeInterval: 1.5)
        up.tap()
        XCTAssertTrue(down.waitForExistence(timeout: 5), "no way to the end")
        tap("back")
        tap("session-claude")
        thereAndBack("60")
        // Nothing has come since then.
        tap("back")
        tap("session-claude")
        Thread.sleep(forTimeInterval: 2)
        XCTAssertFalse(up.exists, "nothing is new")
        XCTAssertFalse(line.exists, "nothing is new")
    }

    /// In Terminal nobody saw what came in the conversation.
    func testBackFromTheTerminal() {
        opened("back-60")
        tap("pane-terminal")
        Thread.sleep(forTimeInterval: 2)
        tap("pane-conversation")
        thereAndBack("terminal")
    }

    /// The line is just above the screen, so the end is hardly out of it once they are there.
    func testShortWayBack() {
        opened("back-12")
        tap("back")
        tap("session-claude")
        thereAndBack("short")
    }

    /// The app was left with the page open, and what is new comes a moment after it is back.
    func testBackToTheApp() {
        opened("back-600")
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        app.activate()
        thereAndBack("600")
    }

    /// The system ended the app meanwhile. So many rows are new that the page begins a little above the first of
    /// them, and the ones before come in once somebody is there.
    func testAfterTheAppWasEnded() {
        opened("back-60", extra: ["-keeps"])
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        app.terminate()
        app.launchArguments = ["-fake", "since-98", "-keeps"]
        app.launch()
        XCTAssertTrue(exists("message-field"), "not back in the session")
        thereAndBack("ended")
    }

    /// The rows between come late from the computer. Meanwhile somebody reads up a little and the agent goes on:
    /// neither moves what they read.
    func testReadsWhileTheRestComes() {
        opened("back-60", extra: ["-keeps"])
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        app.terminate()
        app.launchArguments = ["-fake", "since-late-98", "-keeps"]
        app.launch()
        XCTAssertTrue(exists("message-field"), "not back in the session")
        let list = app.scrollViews.firstMatch
        let from = list.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3))
        from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: 250)),
                   withVelocity: 900, thenHoldForDuration: 0.3)
        let read = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Report")).allElementsBoundByIndex
            .first { $0.frame.minY > top + 20 && $0.isHittable }
        guard let read else { return XCTFail("nothing is read") }
        let words = read.label
        let before = read.frame.minY
        XCTAssertFalse(row("Said while the older").exists, "too late to see it come")
        XCTAssertTrue(row("Said while the older").waitForExistence(timeout: 14), "the agent said nothing")
        XCTAssertEqual(app.staticTexts[words].firstMatch.frame.minY, before, accuracy: 1, "what came at the end moved the page")
        XCTAssertTrue(row("Said right as").waitForExistence(timeout: 8), "the rest didn't come")
        XCTAssertTrue(row("Report 96:").exists, "the rest isn't above")
        Thread.sleep(forTimeInterval: 1)
        XCTAssertEqual(app.staticTexts[words].firstMatch.frame.minY, before, accuracy: 1, "what came above moved the page")
        shot("late-reads")
    }

    /// They leave again before the place where they had stopped is here. It isn't lost.
    func testLeavesWhileTheRestComes() { leaves(for: 1) }

    /// It comes while they are in Terminal. The arrow is there as they return, and takes the first tap.
    func testTheRestComesBehindTheTerminal() { leaves(for: 14) }

    private func leaves(for seconds: TimeInterval) {
        opened("back-60", extra: ["-keeps"])
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        app.terminate()
        app.launchArguments = ["-fake", "since-late-98", "-keeps"]
        app.launch()
        XCTAssertTrue(exists("message-field"), "not back in the session")
        Thread.sleep(forTimeInterval: 2)
        XCTAssertFalse(up.exists, "too late to leave before")
        tap("pane-terminal")
        Thread.sleep(forTimeInterval: seconds)
        tap("pane-conversation")
        XCTAssertTrue(up.waitForExistence(timeout: 30), "no way to where the person stopped")
        up.tap()
        XCTAssertTrue(line.waitForExistence(timeout: 5), "no line")
        let below = row("api has finished").frame.minY - line.frame.maxY
        XCTAssertTrue((0..<30).contains(below), "not above the first new row: \(below)")
    }

    /// What is new fits on the screen: there is a line and nothing to tap. It stays where it is when more comes.
    func testAFewNewRows() {
        opened("back-4")
        tap("back")
        tap("session-claude")
        XCTAssertTrue(line.waitForExistence(timeout: 5), "no line")
        Thread.sleep(forTimeInterval: 1)
        XCTAssertFalse(up.exists, "a way to what is on the screen")
        shot("few-1-opened")
        let first = row("api has finished")
        let below = first.frame.minY - line.frame.maxY
        let times = times
        tap("message-field")
        app.typeText("Yes")
        tap("send")
        XCTAssertTrue(row("Done. Tell me").waitForExistence(timeout: 8))
        XCTAssertEqual(first.frame.minY - line.frame.maxY, below, accuracy: 1)
        // The oldest rows go as more come.
        let stay = times.dropFirst().joined(separator: "|")
        XCTAssertTrue(self.times.joined(separator: "|").contains(stay), "\(self.times) after \(times)")
        XCTAssertFalse(up.exists, "it was seen already")
        shot("few-2-more-came")
    }

    /// Somebody who reads further up comes back to what they were reading, and the line is below them.
    func testBackToWhatWasRead() {
        opened("back-60")
        let list = app.scrollViews.firstMatch
        list.swipeDown()
        list.swipeDown()
        Thread.sleep(forTimeInterval: 1)
        let read = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Report")).allElementsBoundByIndex
            .first { $0.frame.minY > top + 20 && $0.isHittable }
        guard let read else { return XCTFail("nothing is read") }
        let words = read.label
        let before = read.frame.minY
        shot("read-1-before")
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        app.activate()
        XCTAssertTrue(line.waitForExistence(timeout: 5), "no line")
        Thread.sleep(forTimeInterval: 1)
        XCTAssertEqual(app.staticTexts[words].firstMatch.frame.minY, before, accuracy: 1, "the page moved")
        XCTAssertGreaterThan(line.frame.minY, before, "the line is not below")
        XCTAssertFalse(up.exists)
        XCTAssertTrue(down.exists)
        shot("read-2-after")
        // Away once more: the line stays, and so does the page.
        let there = line.frame.minY
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        app.activate()
        Thread.sleep(forTimeInterval: 2)
        XCTAssertEqual(line.frame.minY, there, accuracy: 1, "the line moved")
    }

    func testTimesInTheLargestText() {
        opened("since-60", extra: ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"])
        XCTAssertGreaterThan(times.count, 0)
        shot("large-1")
        app.scrollViews.firstMatch.swipeDown()
        shot("large-2")
    }
}
