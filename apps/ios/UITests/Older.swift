// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Somebody reads back in a long conversation. The rows before those that are drawn come in above them, and
// what they read stays where it is.

import XCTest

extension Screens {
    /// Where the rows stand, by their number. All from one look: asked one by one they take seconds.
    private var tops: [Int: CGFloat] {
        guard let page = try? app.scrollViews.firstMatch.snapshot() else { return [:] }
        var tops: [Int: CGFloat] = [:]
        var left: [any XCUIElementSnapshot] = [page]
        while let next = left.popLast() {
            left += next.children
            guard next.label.hasPrefix("Row "), let n = Int(next.label.dropFirst(4).prefix { $0 != "." }) else { continue }
            tops[n] = next.frame.minY
        }
        return tops
    }

    /// The last row that begins above the lower part of the screen. In the largest text it can be higher than that.
    private var read: (number: Int, top: CGFloat)? {
        tops.filter { $0.value < 600 }.max { $0.key < $1.key }.map { ($0.key, $0.value) }
    }

    /// The page glides on after it, unless the finger is slow.
    private func drag(_ by: CGFloat, _ speed: XCUIGestureVelocity = 900) {
        let from = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3))
        from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: by)),
                   withVelocity: speed, thenHoldForDuration: 0.3)
    }

    /// From the end past the rows that are drawn at first, and on to this one.
    private func readsBack(to end: Int, _ extra: [String] = []) {
        open("long-way", extra: extra)
        tap("session-claude")
        XCTAssertTrue(exists("message-field"))
        Thread.sleep(forTimeInterval: 1)
        readsOn(from: 221, to: end)
    }

    /// By hand from below this row to the other one.
    private func readsOn(from start: Int, to end: Int) {
        var last = start
        for n in 0..<60 {
            guard let before = read else { return XCTFail("no row on the screen") }
            XCTAssertLessThan(before.number, last + 1, "the page went back")
            XCTAssertGreaterThan(before.number, last - 25, "rows were skipped")
            last = before.number
            if last < end { return }
            // A page of the computer takes two seconds, and something new comes in at the end before it.
            if n % 4 == 3 || (90..<145).contains(last) {
                Thread.sleep(forTimeInterval: 2.5)
                XCTAssertEqual(tops[before.number] ?? 0, before.top, accuracy: 1, "row \(before.number) moved by itself")
            }
            drag(350)
        }
        XCTFail("row \(end) wasn't reached")
    }

    /// Those that the phone has, and those of the computer.
    func testOlderRowsComeInAbove() { readsBack(to: 40) }

    func testOlderRowsComeInAboveTheLargestText() {
        readsBack(to: 150, ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"])
    }

    /// A card is answered while somebody reads further up, and the row that it stood for comes back at the end. They
    /// stay where they are, then and as they read on past the rows that are drawn.
    func testReadsOnAfterAnAnswer() {
        open("long-way-asked")
        notNow()
        tap("session-claude")
        XCTAssertTrue(exists("allow"), "no card")
        Thread.sleep(forTimeInterval: 1)
        // Further up than the card is high: from less, the page is at its end again once the card has gone.
        for _ in 0..<2 { drag(350) }
        Thread.sleep(forTimeInterval: 2)
        guard let before = read else { return XCTFail("no row on the screen") }
        XCTAssertLessThan(before.number, 212, "not further up")
        tap("allow")
        XCTAssertTrue(app.buttons["allow"].waitForNonExistence(timeout: 8), "the card stays")
        Thread.sleep(forTimeInterval: 1)
        XCTAssertEqual(tops[before.number] ?? 0, before.top, accuracy: 1, "the answer moved the page")
        readsOn(from: before.number + 1, to: 130)
    }

    /// The finger is on the page while they come, for four seconds each time. The page goes as far as it does.
    /// The phone has the rows from 121 on, and asks for those before them a little below that.
    func testOlderRowsComeInUnderAFinger() {
        readsBack(to: 156)
        var far: [CGFloat] = []
        let drawn = tops.count
        for _ in 0..<6 {
            guard let before = read else { return XCTFail("no row on the screen") }
            drag(200, 50)
            guard let after = tops[before.number] else { return XCTFail("row \(before.number) is gone") }
            far.append(after - before.top)
        }
        XCTAssertGreaterThan(tops.count, drawn + 50, "nothing came in above")
        XCTAssertGreaterThan(far.min() ?? 0, 150, "\(far)")
        // A row that comes in at the end is 34 points high.
        XCTAssertLessThan((far.max() ?? 0) - (far.min() ?? 0), 12, "\(far)")
    }

    /// A flick: the rows come in while the page glides, and it glides on from where it was.
    func testOlderRowsComeInWhileItGlides() {
        open("long-way")
        tap("session-claude")
        XCTAssertTrue(exists("message-field"))
        Thread.sleep(forTimeInterval: 1)
        var last = 221
        for _ in 0..<24 {
            app.scrollViews.firstMatch.swipeDown(velocity: .fast)
            guard let now = read else { return XCTFail("no row on the screen") }
            XCTAssertLessThan(now.number, last + 1, "the page went back")
            XCTAssertGreaterThan(now.number, last - 30, "rows were skipped")
            last = now.number
            if last < 90 { break }
        }
        XCTAssertLessThan(last, 90, "the computer's rows weren't reached")
    }
}
