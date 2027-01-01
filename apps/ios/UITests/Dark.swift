// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The pages that are made of the system's lists look like the rest of the app in the dark too.

import XCTest

extension Screens {
    func testRowsInTheDarkHaveTheCardsColour() throws {
        XCUIDevice.shared.appearance = .dark
        defer { XCUIDevice.shared.appearance = .light }
        open("demo")
        notNow()
        tap("machine-Studio Mac")
        try card(behind: "Add a phone")
        shot("31-machine")
        app.navigationBars.buttons.firstMatch.tap()
        tap("tab-settings")
        try card(behind: "Sign in")
        try card(behind: "Text size")
        shot("31-settings")
        tap("settings-account")
        try card(behind: "Send me a code")
        shot("31-account")
    }

    /// The row with these words has the blue of a card, and not the grey that the system gives it.
    private func card(behind words: String, file: StaticString = #filePath, line: UInt = #line) throws {
        let row = app.cells.containing(NSPredicate(format: "label BEGINSWITH %@", words)).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 6), "no row with \(words)", file: file, line: line)
        // A page that is still coming in moves.
        Thread.sleep(forTimeInterval: 1)
        let at = CGPoint(x: row.frame.minX + 8, y: row.frame.midY)
        let (red, green, blue) = try colour(at: at)
        let apart = max(abs(red - 0x14), abs(green - 0x24), abs(blue - 0x2C))
        XCTAssertLessThan(apart, 5, "\(words) stands on \(red), \(green), \(blue)", file: file, line: line)
    }

    private func colour(at point: CGPoint) throws -> (Int, Int, Int) {
        let image = try XCTUnwrap(XCUIScreen.main.screenshot().image.cgImage)
        let scale = CGFloat(image.width) / app.frame.width
        let dot = try XCTUnwrap(image.cropping(to: CGRect(x: point.x * scale, y: point.y * scale, width: 1, height: 1)))
        var bytes = [UInt8](repeating: 0, count: 4)
        try bytes.withUnsafeMutableBytes { bytes in
            let page = try XCTUnwrap(CGContext(
                data: bytes.baseAddress, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
                space: XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB)),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
            page.draw(dot, in: CGRect(x: 0, y: 0, width: 1, height: 1))
        }
        return (Int(bytes[0]), Int(bytes[1]), Int(bytes[2]))
    }
}
