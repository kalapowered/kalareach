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

    /// The first row that is wholly on the screen.
    private var read: (number: Int, top: CGFloat)? {
        tops.filter { $0.value > 150 && $0.value < 600 }.min { $0.key < $1.key }.map { ($0.key, $0.value) }
    }

    /// The finger moves the page and stays on it a moment, so nothing glides.
    private func drag(_ by: CGFloat) {
        let from = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3))
        from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: by)),
                   withVelocity: 900, thenHoldForDuration: 0.3)
    }

    private func readsBack(_ extra: [String] = []) {
        open("long-way", extra: extra)
        tap("session-claude")
        XCTAssertTrue(exists("message-field"))
        Thread.sleep(forTimeInterval: 1)
        // By hand past the rows that are drawn at first, those that the phone has, and those of the computer.
        var last = 221
        for n in 0..<40 {
            guard let before = read else { return XCTFail("no row on the screen") }
            XCTAssertLessThan(before.number, last + 1, "the page went back")
            XCTAssertGreaterThan(before.number, last - 25, "rows were skipped")
            last = before.number
            if last < 90 { break }
            // A page of the computer takes two seconds, and something new comes in at the end before it.
            if n % 4 == 3 || last < 145 {
                Thread.sleep(forTimeInterval: 2.5)
                XCTAssertEqual(tops[before.number] ?? 0, before.top, accuracy: 1, "row \(before.number) moved by itself")
            }
            drag(350)
        }
        XCTAssertLessThan(last, 90, "the computer's rows weren't reached")
    }

    func testOlderRowsComeInAbove() { readsBack() }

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
